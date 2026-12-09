//! OMP loads a native TypeScript extension in-process: exact tool names and no
//! JSON-RPC bridge. The extension declares the mx tools' approval policies
//! itself. This module builds the extension text (with the canonical rule
//! injected and the binary path left as a sentinel for the tracked copy) and
//! wires it into a worker launch.
//!
//! Everything OMP-specific lives here: the launch spec, the driver (spawn plan,
//! MCP wiring, `mx install`), the per-worker session directory and the doctor
//! wiring path.
//!
//! Policy fallback, documented rather than aligned (HA-05): the extension
//! template treats an unset `MX_TOOLS` as unrestricted registration (a
//! standalone install with no mx policy) and empty/`none` as deny-all. A
//! spawned worker always receives `MX_TOOLS` from the launch environment
//! (`worker::spawn_support::build_envs`), so the fallback only applies to a
//! non-mx launch; and registration is not enforcement: `mx mcp` re-checks
//! the worker record's policy on every call, so the worst case of a missing
//! `MX_TOOLS` is a tool visible to the model whose calls the server refuses.
//! Do not "fix" the fallback to deny-all: a standalone OMP install has no
//! record to fall back to and would lose its tools.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::harness::ctx::{HarnessCtx, HarnessDriver, SpawnPlan};
use crate::mcpconfig::capabilities::capability_rule_paragraph;
use crate::mcpconfig::install::install_result;
use crate::mcpconfig::setup::McpSetup;
use crate::util::{atomic_write, display_safe};

use super::{Builtin, HarnessSpec};

const SPEC: HarnessSpec = HarnessSpec {
    name: "omp",
    label: "OMP",
    command: "omp",
    args: &[],
    prompt: "{task}",
    // OMP's --append-system-prompt replaces .omp/APPEND_SYSTEM.md instead of
    // adding to it. Its extension receives the brief through MX_BRIEF.
    brief_args: &[],
    resume_args: &[],
    // OMP takes `--model=<value>` (fuzzy names, or provider/name) and prints
    // its catalog as JSON.
    model_args: &["--model={model}"],
    models: &[],
    models_command: &["omp", "models", "--json"],
    models_json_key: "selector",
    models_column: 0,
    models_skip_lines: 0,
};

pub(crate) static BUILTIN: Builtin = Builtin {
    spec: &SPEC,
    aliases: &[],
    driver: &Driver,
    wiring_path: Some(wiring_path),
};

/// OMP's persistent wiring is the project extension file.
fn wiring_path(root: &Path) -> (&'static str, PathBuf) {
    (
        "project",
        root.join(".omp").join("extensions").join("mx-omp.ts"),
    )
}

/// Directory holding one worker's OMP conversations, keyed by its tmux session
/// name. The prefix and slug are already validated, so the path stays simple.
pub(crate) fn omp_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("omp")
        .join("sessions")
        .join(session)
}

struct Driver;

impl HarnessDriver for Driver {
    fn spawn_plan(&self, ctx: &HarnessCtx<'_>) -> Result<SpawnPlan, String> {
        // OMP otherwise stores every conversation of a project in one
        // directory, and --continue would resume whichever worker last wrote
        // there. A dedicated directory isolates this worker from its siblings.
        // It also keeps resume independent of the pane's tmux breadcrumb.
        let dir = omp_session_dir(ctx.root, ctx.session);
        crate::util::ensure_dir(&dir).map_err(|e| {
            format!(
                "cannot create OMP session directory {}: {}",
                crate::util::display_safe(&dir.display().to_string(), false),
                crate::util::display_safe(&e.to_string(), false)
            )
        })?;
        let mut args = vec!["--session-dir".to_string(), dir.display().to_string()];
        if ctx.resume && !ctx.fresh {
            args.push("--continue".to_string());
        }
        Ok(SpawnPlan { args })
    }

    fn setup_mcp(&self, ctx: &HarnessCtx<'_>) -> Result<McpSetup, String> {
        // `mx mcp install` (install-all) reaches setup with no worker
        // identity: there is no session to wire, only the persistent
        // project integration to describe. That call must have `install`
        // semantics - write the discoverable tracked extension under
        // `.omp/extensions` and let project discovery load it (no `-e`) -
        // not the private per-worker copy below, which doctor rightly
        // reports as unwired (HA-02). A real spawn always names its worker.
        if ctx.worker.trim().is_empty() {
            let file = write_installed_omp_extension(ctx.root)?;
            return Ok(McpSetup {
                args: vec![],
                files: vec![file],
            });
        }
        let mx_s = HarnessCtx::mx();
        let installed = ctx.root.join(".omp").join("extensions").join("mx-omp.ts");
        // A copy written by an older mx keeps advertising the tool schema of that
        // binary: an upgrade would leave workers without the new arguments (mx_tools)
        // forever. Refresh a stale copy in place; when the project is
        // read-only the spawn still proceeds with the private copy below, and "mx
        // install omp" is the repair.
        if installed.exists() {
            let fresh = std::fs::read_to_string(&installed)
                .is_ok_and(|text| omp_extension_is_current(&text));
            // The tracked copy is refreshed with the sentinel body, never with this
            // machine's binary path: a spawn must not rewrite a file the repository
            // tracks with a machine-specific absolute path. The template falls back
            // to `mx` on PATH while the sentinel is intact.
            let usable = fresh || atomic_write(&installed, &omp_extension_tracked_body()).is_ok();
            if usable {
                return Ok(McpSetup {
                    args: vec!["-e".into(), installed.display().to_string()],
                    files: vec![installed],
                });
            }
        }
        let dir = crate::util::project_state_dir(ctx.root).join("omp");
        crate::util::ensure_dir(&dir).map_err(|e| {
            format!(
                "cannot create {}: {}",
                display_safe(&dir.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        let file = dir.join("mx-omp.ts");
        atomic_write(&file, &omp_extension_body(&mx_s)).map_err(|e| {
            format!(
                "cannot write {}: {}",
                display_safe(&file.display().to_string(), false),
                display_safe(&e.to_string(), false)
            )
        })?;
        Ok(McpSetup {
            args: vec!["-e".into(), file.display().to_string()],
            files: vec![file],
        })
    }

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        let file = write_installed_omp_extension(root)?;
        install_result(root, vec![file], "AGENTS.md")
    }
}

/// Write the persistent OMP extension `mx install omp` installs, so an
/// install-all setup and an explicit install cannot disagree (HA-02): the
/// tracked sentinel body under `.omp/extensions`, never this machine's
/// binary path (a repository-tracked file must not bake an absolute path,
/// and the template resolves `mx` on PATH). This is the same body a spawn
/// writes into the tracked copy (see `setup_mcp`).
fn write_installed_omp_extension(root: &Path) -> Result<PathBuf, String> {
    let dir = root.join(".omp").join("extensions");
    crate::util::ensure_dir(&dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let file = dir.join("mx-omp.ts");
    atomic_write(&file, &omp_extension_tracked_body()).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(file)
}

/// The declaration `omp_extension_body` rewrites. A file still carrying it was
/// written before the rule existed (or by a template copy) and must not be
/// treated as current: the fingerprint covers the template *and* the rule, so a
/// body that kept the sentinel would advertise the fallback description while
/// looking up to date.
const OMP_RULE_DECLARATION: &str = "= \"__MX_CAPABILITY_RULE__\";";

/// Escape a value for the inside of a JavaScript double-quoted string.
fn js_string_literal(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The extension text with the canonical rule injected and the binary path left
/// as its sentinel. This is what the repository commits: it carries the rule a
/// model reads while deciding, and it survives a spawn without mx rewriting the
/// tracked file with a machine-specific path.
pub(crate) fn omp_extension_rule_body() -> &'static str {
    static BODY: OnceLock<String> = OnceLock::new();
    BODY.get_or_init(|| {
        include_str!("../../../tools/mx-omp.ts").replacen(
            "__MX_CAPABILITY_RULE__",
            &js_string_literal(&capability_rule_paragraph()),
            1,
        )
    })
    .as_str()
}

/// The OMP extension text with the binary path and the canonical capability
/// rule baked in. `replacen(1)`: only the declaration gets the value; the
/// guard inside the next line must keep its sentinel, otherwise the comparison
/// always matches and the fallback never fires.
pub(crate) fn omp_extension_body(mx: &str) -> String {
    let body = omp_extension_rule_body();
    let bin = js_string_literal(mx);
    let fp = extension_fingerprint();
    let mut out = String::with_capacity(fp.len() + 1 + body.len() + bin.len());
    out.push_str(&fp);
    out.push('\n');
    match body.find("__MX_BIN__") {
        Some(pos) => {
            out.push_str(&body[..pos]);
            out.push_str(&bin);
            out.push_str(&body[pos + "__MX_BIN__".len()..]);
        }
        None => out.push_str(body),
    }
    out
}

/// The extension text for a copy the repository tracks: the fingerprint and the
/// canonical rule, with the binary path left as its sentinel so a spawn never
/// bakes a machine-specific absolute path into a tracked file. The template
/// resolves the sentinel to `mx` on PATH.
pub(crate) fn omp_extension_tracked_body() -> String {
    format!("{}\n{}", extension_fingerprint(), omp_extension_rule_body())
}

/// Marker identifying the extension text this binary would write. A copy
/// without it comes from an older mx and is refreshed before use, so an
/// upgraded binary never keeps advertising a stale tool schema. The hash
/// covers the template and the injected capability rule — the two things that
/// change the text — and nothing else.
pub(crate) fn extension_fingerprint() -> String {
    static FINGERPRINT: OnceLock<String> = OnceLock::new();
    FINGERPRINT
        .get_or_init(|| {
            let seeded = format!(
                "{}\u{0}{}",
                include_str!("../../../tools/mx-omp.ts"),
                capability_rule_paragraph()
            );
            format!(
                "// mx-extension-schema: {:016x}",
                crate::util::fnv1a(&seeded)
            )
        })
        .clone()
}

/// True when the installed copy is the text this binary would write. A file
/// that kept `OMP_RULE_DECLARATION` is rejected even if its header matches.
fn omp_extension_is_current(text: &str) -> bool {
    text.contains(&extension_fingerprint()) && !text.contains(OMP_RULE_DECLARATION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcpconfig::setup::setup_in;

    #[test]
    fn omp_setup_loads_native_extension_without_blocking_tools() {
        let root = crate::util::TempRoot::new("mcpo");
        std::fs::create_dir_all(&root).unwrap();
        let setup = setup_in(
            &root,
            "omp",
            "reviewer",
            "",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        assert_eq!(setup.args.first().map(String::as_str), Some("-e"));
        assert!(!setup.args.iter().any(|a| a == "--exclude-tools"));
        assert!(!setup.args.iter().any(|a| a == "--tools"));
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        assert!(text.contains("registerTool"));
        assert!(text.contains("spawn_worker"));
    }

    /// HA-02: the install-all setup (no worker identity, as `mx mcp
    /// install` calls it) writes the same tracked extension `install`
    /// writes under `.omp/extensions` - discoverable, no `-e` needed -
    /// and never the private `.mx/omp` copy a spawn falls back to.
    #[test]
    fn omp_install_all_setup_uses_install_semantics() {
        let root = crate::util::TempRoot::new("mcpompall");
        std::fs::create_dir_all(&root).unwrap();
        let setup = setup_in(
            &root,
            "omp",
            "",
            "",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        assert!(setup.args.is_empty(), "{:?}", setup.args);
        let expected = root.join(".omp").join("extensions").join("mx-omp.ts");
        assert_eq!(setup.files, vec![expected.clone()]);
        assert!(
            !root.join(".mx").join("omp").join("mx-omp.ts").exists(),
            "install-all must not fall back to the private .mx/omp copy"
        );
        let text = std::fs::read_to_string(&expected).unwrap();
        assert_eq!(text, omp_extension_tracked_body());
    }

    #[test]
    fn a_sentinel_bearing_extension_is_never_current() {
        let injected = format!("{}\n{}", extension_fingerprint(), omp_extension_rule_body());
        assert!(!injected.contains(OMP_RULE_DECLARATION));
        assert!(omp_extension_is_current(&injected));
        let sentinel = format!(
            "{}\n{}",
            extension_fingerprint(),
            include_str!("../../../tools/mx-omp.ts")
        );
        assert!(!omp_extension_is_current(&sentinel));
        assert!(!omp_extension_is_current("// generated by an older mx\n"));
        let template = include_str!("../../../tools/mx-omp.ts");
        let declaration = template
            .find(OMP_RULE_DECLARATION)
            .expect("declaration gone");
        let guard = template
            .find("=== \"__MX_CAPABILITY_RULE__\"")
            .expect("guard gone");
        assert!(declaration < guard);
        let body = omp_extension_body("mx");
        assert!(!body.contains(OMP_RULE_DECLARATION));
        assert_eq!(body.matches(&capability_rule_paragraph()).count(), 1);
    }

    #[test]
    fn the_committed_extension_carries_the_rule() {
        let tracked = include_str!("../../../.omp/extensions/mx-omp.ts");
        assert!(!tracked.contains(OMP_RULE_DECLARATION));
        assert!(tracked.contains(&capability_rule_paragraph()));
    }
}
