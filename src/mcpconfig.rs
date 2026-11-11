//! Per-session MCP wiring. Each harness gets the mx server natively, without
//! requiring writes to the user's global config directories.
use crate::config::Config;
use crate::util::atomic_write;
use std::path::{Path, PathBuf};

pub fn mx_binary() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mx"))
}

/// Marker so re-installing updates our block instead of duplicating it.
const INSTRUCTIONS_BEGIN: &str = "<!-- mx:begin -->";
const INSTRUCTIONS_END: &str = "<!-- mx:end -->";

/// Tools advertised to every harness. `tools/list`, the Codex
/// `enabled_tools` blocks and the instructions all derive from this list.
pub const TOOL_NAMES: &[&str] = &[
    "spawn_worker",
    "wait_workers",
    "list_workers",
    "read_worker",
    "message_worker",
    "message_parent",
    "message_children",
    "set_worker_status",
];

/// Longest server-side wait accepted by `wait_workers`.
pub const WAIT_WORKERS_MAX_SEC: u64 = 120;
/// Codex's per-call timeout must outlive the longest `wait_workers` request.
pub const TOOL_TIMEOUT_SEC: u64 = 130;

/// Instructions the harness reads as a project context file. MCP only exposes
/// the tools; without this text the model does not know they exist when the
/// harness is started outside mx.
/// One-line reminder injected into the harness system prompt.
pub fn prompt_note() -> String {
    format!(
        "You have the mx worker tools: {}. Use spawn_worker when work should run in its own persistent tmux session with a separate harness; use wait_workers instead of polling list_workers. Built-in subagents remain available for quick in-process tasks.",
        TOOL_NAMES.join(", ")
    )
}

pub fn instructions_text() -> String {
    let mut out = String::new();
    out.push_str(INSTRUCTIONS_BEGIN);
    out.push('\n');
    out.push_str(&instructions_body());
    out.push_str(INSTRUCTIONS_END);
    out.push('\n');
    out
}

/// Ensure every advertised tool is named in the harness instructions.
#[cfg(test)]
pub fn tool_names_missing_from_instructions() -> Vec<&'static str> {
    let text = instructions_text();
    TOOL_NAMES
        .iter()
        .copied()
        .filter(|name| !text.contains(name))
        .collect()
}

/// Instruction prose for MCP's `initialize` result, without the file markers.
pub fn instructions_body() -> String {
    let mut out = String::new();
    out.push_str("## mx workers\n\n");
    out.push_str("This project uses `mx` to run workers: isolated tmux sessions, each with its own\n");
    out.push_str("harness. The native tools are ");
    out.push_str(&TOOL_NAMES.join(", "));
    out.push_str(".\n\n");
    out.push_str("- Use `spawn_worker` for parallel work that should keep running in its own\n");
    out.push_str("  session. Your built-in subagents still work and remain appropriate for quick\n");
    out.push_str("  in-process tasks.\n");
    out.push_str("- Use `wait_workers` to wait for them, then `list_workers` and\n");
    out.push_str("  `read_worker` to inspect them.\n");
    out.push_str("- Each worker records its parent, so the dashboard shows the tree.\n");
    out.push_str("- If the tools are unavailable, use the CLI: `mx worker spawn --name NAME --task \"...\"`.\n");
    out
}

fn enabled_tools_toml() -> String {
    let names: Vec<String> = TOOL_NAMES
        .iter()
        .map(|name| format!("\"{}\"", name))
        .collect();
    format!("[{}]", names.join(","))
}

pub fn write_instructions(root: &Path, file_name: &str) -> Result<PathBuf, String> {
    let path = root.join(file_name);
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let block = instructions_text();
    let body = if let (Some(start), Some(end)) = (
        existing.find(INSTRUCTIONS_BEGIN),
        existing.find(INSTRUCTIONS_END),
    ) {
        let end = end + INSTRUCTIONS_END.len();
        format!("{}{}{}", &existing[..start], block, &existing[end..])
    } else if existing.trim().is_empty() {
        block
    } else {
        format!("{}\n\n{}", existing.trim_end(), block)
    };
    atomic_write(&path, &body).map_err(|e| format!("cannot write {}: {}", path.display(), e))?;
    Ok(path)
}

pub struct McpSetup {
    pub args: Vec<String>,
    pub files: Vec<PathBuf>,
}

/// Prepare the MCP wiring for one harness in this project.
///
/// Claude and Codex accept a per-invocation config, which keeps the user's
/// global configuration untouched. Pi and OMP discover project-scoped JSON.
pub fn setup(root: &Path, harness: &str) -> Result<McpSetup, String> {
    setup_for_worker(root, harness, "")
}

/// Same as `setup`, but tells the MCP server which worker owns it. Codex does
/// not reliably forward the worker's environment to MCP children, so the parent
/// name is passed explicitly instead of relying on inheritance.
pub fn setup_for_worker(
    root: &Path,
    harness: &str,
    worker: &str,
) -> Result<McpSetup, String> {
    setup_with_parent(root, harness, worker, "")
}

/// `worker` is the session's own name; `parent` is the worker that spawned it.
/// They must stay distinct: `message_parent` targets the parent, `spawn_worker`
/// records this worker as the parent of its children.
pub fn setup_with_parent(
    root: &Path,
    harness: &str,
    worker: &str,
    parent: &str,
) -> Result<McpSetup, String> {
    let kind = harness_kind(harness);
    let harness = kind.as_str();
    // Only OMP and Codex receive the native mx tools for now. Claude and Pi
    // use their own wiring until their flag sets are validated.
    if !matches!(harness, "omp" | "codex") {
        return Ok(McpSetup {
            args: vec![],
            files: vec![],
        });
    }
    let mx = mx_binary();
    let mx_s = mx.display().to_string();
    match harness {
        "codex" => {
            // The mx server must run as a child of this worker's session so it
            // inherits MX_AGENT and records the right parent. That requires a
            // per-invocation config, which makes Codex run embedded: say so
            // explicitly with --no-daemon to avoid the shared-server warning.
            let args = format!(
                // No `env` table: MCP servers must inherit the worker's
                // environment so MX_AGENT (the parent) survives. Declaring env
                // replaces it, which silently flattened the tree.
                "mcp_servers.mx={{command={},args=[\"mcp\",\"--self\",{}{}],startup_timeout_sec=10,tool_timeout_sec={},enabled_tools={},default_tools_approval_mode=\"approve\"}}",
                toml_string(&mx_s),
                toml_string(worker),
                if parent.trim().is_empty() {
                    String::new()
                } else {
                    format!(",\"--parent\",{}", toml_string(parent))
                },
                TOOL_TIMEOUT_SEC,
                enabled_tools_toml(),
            );
            Ok(McpSetup {
                args: vec![
                    "--no-daemon".into(),
                    "-c".into(),
                    args,
                    "-c".into(),
                    "approval_policy=\"never\"".into(),
                ],
                files: vec![],
            })
        }
        "omp" => {
            // OMP loads a native TypeScript extension in-process: exact tool
            // names, no JSON-RPC bridge, and `exec` approval per call.
            // Always pass -e: OMP only discovers .omp/extensions from its cwd,
            // and a worker may run in a different directory. The extension's
            // own guard prevents double registration.
            let installed = root.join(".omp").join("extensions").join("mx-omp.ts");
            if installed.exists() {
                return Ok(McpSetup {
                    args: vec!["-e".into(), installed.display().to_string()],
                    files: vec![installed],
                });
            }
            let dir = crate::util::project_state_dir(root).join("omp");
            crate::util::ensure_dir(&dir)
                .map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
            let file = dir.join("mx-omp.ts");
            // replacen(1): only the declaration gets the absolute path. The
            // guard inside mxBinary() must keep its sentinel, otherwise the
            // comparison always matches and falls back to PATH.
            atomic_write(
                &file,
                &include_str!("../tools/mx-omp.ts").replacen(
                    "__MX_BIN__",
                    &mx_s.replace('\\', "\\\\").replace('"', "\\\""),
                    1,
                ),
            )
                .map_err(|e| format!("cannot write {}: {}", file.display(), e))?;
            Ok(McpSetup {
                args: vec!["-e".into(), file.display().to_string()],
                files: vec![file],
            })
        }
        _ => Ok(McpSetup {
            args: vec![],
            files: vec![],
        }),
    }
}

fn harness_kind(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for known in ["claude", "codex", "pi", "omp"] {
        if lower.contains(known) {
            return known.to_string();
        }
    }
    lower
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Explicit setup of every harness, for users who want to inspect the files.
pub fn install(root: &Path, cfg: &Config) -> Vec<(String, Result<McpSetup, String>)> {
    cfg.harnesses
        .iter()
        .map(|h| (h.name.clone(), setup(root, &h.name)))
        .collect()
}

/// Write the integration into the harness's own configuration, so `mx` is
/// available there without launching through mx.
///
/// Codex gets an entry in CODEX_HOME/config.toml. OMP gets the extension under
/// its project extension directory. Both are idempotent.
pub fn install_into_harness(
    root: &Path,
    harness: &str,
) -> Result<Vec<PathBuf>, String> {
    match harness_kind(harness).as_str() {
        "codex" => {
            let home = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".codex")))
                .ok_or("cannot locate CODEX_HOME or HOME")?;
            let config = home.join("config.toml");
            crate::util::ensure_dir(&home)
                .map_err(|e| format!("cannot create {}: {}", home.display(), e))?;
            let mx = mx_binary().display().to_string();
            let root_s = root.display().to_string();
            let block = format!(
                "\n[mcp_servers.mx]\ncommand = {}\nargs = [\"mcp\", \"--root\", {}]\nstartup_timeout_sec = 10\ntool_timeout_sec = {}\nenabled_tools = {}\ndefault_tools_approval_mode = \"approve\"\n",
                toml_string(&mx),
                toml_string(&root_s),
                TOOL_TIMEOUT_SEC,
                enabled_tools_toml(),
            );
            let existing = std::fs::read_to_string(&config).unwrap_or_default();
            // `developer_instructions` is a ROOT key: it must appear before the
            // first [table], otherwise TOML binds it to that table and Codex
            // ignores it as mcp_servers.mx.developer_instructions.
            let body = rewrite_codex_config(&existing, &block, &prompt_note());
            atomic_write(&config, &body)
                .map_err(|e| format!("cannot write {}: {}", config.display(), e))?;
            let mut files = vec![config];
            files.push(write_instructions(root, "AGENTS.md")?);
            Ok(files)

        }
        "omp" => {
            let dir = root.join(".omp").join("extensions");
            let mx_path = mx_binary().display().to_string();
            crate::util::ensure_dir(&dir)
                .map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
            let file = dir.join("mx-omp.ts");
            atomic_write(
                &file,
                &include_str!("../tools/mx-omp.ts").replacen(
                    "__MX_BIN__",
                    &mx_path.replace('\\', "\\\\").replace('"', "\\\""),
                    1,
                ),
            )
                .map_err(|e| format!("cannot write {}: {}", file.display(), e))?;
            let mut files = vec![file];
            files.push(write_instructions(root, "AGENTS.md")?);
            Ok(files)
        }
        other => Err(format!(
            "`mx install {}` is not supported yet (codex and omp only)",
            other
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_is_not_wired_for_now() {
        let root = std::env::temp_dir().join(format!("mx-mcpc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let setup = setup(&root, "claude").unwrap();
        assert!(setup.args.is_empty());
        assert!(setup.files.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn omp_setup_loads_native_extension_without_blocking_tools() {
        let root = std::env::temp_dir().join(format!("mx-mcpo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let setup = setup(&root, "omp").unwrap();
        // The extension is loaded explicitly and no built-in tool is excluded.
        assert_eq!(setup.args.first().map(String::as_str), Some("-e"));
        assert!(!setup.args.iter().any(|a| a == "--exclude-tools"));
        assert!(!setup.args.iter().any(|a| a == "--tools"));
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        assert!(text.contains("registerTool"));
        assert!(text.contains("spawn_worker"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_setup_inherits_worker_env() {
        let root = std::env::temp_dir().join(format!("mx-mcpx-{}", std::process::id()));
        let setup = setup(&root, "codex").unwrap();
        // Declaring `env` replaces the inherited environment, which drops
        // MX_AGENT and flattens the worker tree. Keep the table env-free.
        let joined = setup.args.join(" ");
        assert!(joined.contains("--no-daemon"), "{joined}");
        assert!(!joined.contains("env="), "the MCP server must inherit env: {joined}");
        assert!(joined.contains("default_tools_approval_mode"), "{joined}");
    }

    #[test]
    fn codex_setup_passes_identity_timeout_and_shared_tools() {
        let root = std::env::temp_dir().join(format!("mx-mcpid-{}", std::process::id()));
        let parented = setup_with_parent(&root, "codex", "child", "parent").unwrap();
        let joined = parented.args.join(" ");
        assert!(joined.contains("\"--self\",\"child\""), "{joined}");
        assert!(joined.contains("\"--parent\",\"parent\""), "{joined}");
        assert!(
            joined.contains(&format!("tool_timeout_sec={}", TOOL_TIMEOUT_SEC)),
            "{joined}"
        );
        for name in TOOL_NAMES {
            assert!(
                joined.contains(&format!("\"{}\"", name)),
                "{} missing: {joined}",
                name
            );
        }
        assert!(!joined.contains("back_to_orchestrator"), "{joined}");

        let unparented = setup(&root, "codex").unwrap();
        let joined = unparented.args.join(" ");
        assert!(!joined.contains("--parent"), "{joined}");
        assert!(joined.contains("\"--self\",\"\""), "{joined}");
    }

    #[test]
    fn enabled_tools_block_matches_the_shared_list() {
        let block = enabled_tools_toml();
        let expected = TOOL_NAMES
            .iter()
            .map(|name| format!("\"{}\"", name))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(block, format!("[{}]", expected));
        assert!(!block.contains("back_to_orchestrator"));
    }

    #[test]
    fn instructions_name_every_advertised_tool() {
        assert_eq!(tool_names_missing_from_instructions(), Vec::<&str>::new());
        assert!(prompt_note().contains("wait_workers"));
    }

    #[test]
    fn codex_timeout_outlives_wait_workers() {
        assert!(TOOL_TIMEOUT_SEC > WAIT_WORKERS_MAX_SEC);
    }

    #[test]
    fn instructions_are_merged_once() {
        let root = std::env::temp_dir().join(format!("mx-instr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("AGENTS.md"), "# Existing project rules\n").unwrap();
        write_instructions(&root, "AGENTS.md").unwrap();
        write_instructions(&root, "AGENTS.md").unwrap();
        let text = std::fs::read_to_string(root.join("AGENTS.md")).unwrap();
        assert!(text.contains("# Existing project rules"));
        assert_eq!(text.matches(INSTRUCTIONS_BEGIN).count(), 1);
        assert!(text.contains("spawn_worker"));
        assert!(text.contains("wait_workers"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Rewrite a Codex config so the mx table is current and
/// `developer_instructions` sits at the root, before any table header.
///
/// TOML binds a key to the last opened table: writing the key at EOF put it
/// under `[mcp_servers.mx]`, where Codex ignored it.
fn rewrite_codex_config(existing: &str, mcp_block: &str, note: &str) -> String {
    // Keep the file's structure intact: root keys stay before the first table,
    // comments stay where they are, and only the mx table plus any
    // developer_instructions line are replaced.
    let mut kept: Vec<String> = Vec::new();
    let mut skipping_mx = false;
    let mut first_table = None;
    let mut lines = existing.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            skipping_mx = trimmed.starts_with("[mcp_servers.mx");
            if !skipping_mx && first_table.is_none() {
                first_table = Some(kept.len());
            }
            if skipping_mx {
                continue;
            }
            kept.push(line.to_string());
            continue;
        }
        if skipping_mx {
            continue;
        }
        if trimmed.starts_with("developer_instructions")
            || trimmed.contains("mcp_servers.mx.developer_instructions")
        {
            // A multi-line TOML value ("""…""") spans several lines. Skipping
            // only the key line leaves the body orphaned and corrupts the file.
            if let Some(rest) = trimmed.split_once('=').map(|(_, v)| v.trim_start()) {
                if rest.starts_with("\"\"\"") || rest.starts_with("'''") {
                    let delim = &rest[..3];
                    let closed = rest.len() > 3 && rest[3..].contains(delim);
                    if !closed {
                        while let Some(next) = lines.next() {
                            if next.contains(delim) {
                                break;
                            }
                        }
                    }
                }
            }
            continue;
        }
        kept.push(line.to_string());
    }
    while kept.last().map(|l| l.trim().is_empty()).unwrap_or(false) {
        kept.pop();
    }
    let note_line = format!("developer_instructions = {}", toml_string(note));
    match first_table {
        Some(idx) => {
            kept.insert(idx, note_line);
            kept.insert(idx + 1, String::new());
        }
        None => {
            if !kept.is_empty() {
                kept.push(String::new());
            }
            kept.push(note_line);
        }
    }
    let mut out = kept.join("\n");
    // Collapse the blank runs introduced by removing the old table.
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out.push_str("\n\n");
    out.push_str(mcp_block.trim_start_matches('\n').trim_end());
    out.push('\n');
    out
}

#[cfg(test)]
mod codex_rewrite_tests {
    use super::*;

    #[test]
    fn developer_instructions_stay_at_root() {
        let existing = "model = \"x\"\n\n[features]\nhooks = true\n\n[history]\npersist = true\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        let root_part = out.split("\n[").next().unwrap();
        assert!(root_part.contains("developer_instructions = \"NOTE\""), "{out}");
        assert!(out.contains("[features]"));
        assert!(out.contains("[history]"));
        assert!(out.contains("[mcp_servers.mx]"));
        // The note must not appear inside any table.
        let in_tables = out.split("\n[").skip(1).collect::<Vec<_>>().join("\n[");
        assert!(!in_tables.contains("developer_instructions"), "{out}");
    }

    #[test]
    fn misplaced_mx_instructions_are_removed() {
        let existing = "[mcp_servers.mx]\ncommand = \"old\"\ndeveloper_instructions = \"old\"\n\n[features]\nhooks = true\n";
        let out = rewrite_codex_config(existing, "\n[mcp_servers.mx]\ncommand = \"mx\"\n", "NOTE");
        assert_eq!(out.matches("developer_instructions").count(), 1, "{out}");
        assert!(out.contains("[features]"));
    }

    #[test]
    fn rewrite_is_idempotent() {
        let existing = "model = \"x\"\n\n[tui]\npet = \"cat\"\n";
        let block = "\n[mcp_servers.mx]\ncommand = \"mx\"\n";
        let once = rewrite_codex_config(existing, block, "NOTE");
        let twice = rewrite_codex_config(&once, block, "NOTE");
        assert_eq!(once, twice);
        assert_eq!(twice.matches("[mcp_servers.mx]").count(), 1);
        assert_eq!(twice.matches("developer_instructions").count(), 1);
        let root = twice.split("\n[").next().unwrap();
        assert!(root.contains("developer_instructions"));
    }
}
