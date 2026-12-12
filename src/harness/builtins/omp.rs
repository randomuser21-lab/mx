//! OMP: the launch spec, the driver and the extension template helpers.
//!
//! mx registers no MCP server for OMP and installs no extension any more: a
//! worker is controlled through the CLI only. What remains here is the launch
//! spec (`--model=`, the model catalog command), the spawn plan, which creates
//! the per-worker session directory, and the `mx install` hook.
//!
//! The extension text builders ([`omp_extension_rule_body`],
//! [`omp_extension_body`], [`extension_fingerprint`]) stay for now: the
//! tracked `.omp/extensions/mx-omp.ts` file and the capability tests still read
//! them. Nothing in this module writes them.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::harness::ctx::{HarnessCtx, HarnessDriver, SpawnPlan};
use crate::mcpconfig::capabilities::capability_rule_paragraph;
use crate::mcpconfig::install::install_result;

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
    wiring_path: None,
};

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

    fn install(&self, _name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        // The project instruction block and nothing else: no extension, no
        // server entry, so a worker exposes no mx tools.
        install_result(root, vec![], "AGENTS.md")
    }
}

/// Escape a value for the inside of a JavaScript double-quoted string.
// Nothing in this module calls these four items since the MCP wiring
// was removed; the capability tests and the tracked
// `.omp/extensions/mx-omp.ts` copy still consume them, so the non-test
// build sees them as dead until the rest of the MCP support lands and
// deletes them with the extension.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by the capability tests until the MCP removal lands")
)]
fn js_string_literal(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The extension text with the canonical rule injected and the binary path left
/// as its sentinel. This is what the repository commits: it carries the rule a
/// model reads while deciding, and it survives a spawn without mx rewriting the
/// tracked file with a machine-specific path.
// Nothing in this module calls these four items since the MCP wiring
// was removed; the capability tests and the tracked
// `.omp/extensions/mx-omp.ts` copy still consume them, so the non-test
// build sees them as dead until the rest of the MCP support lands and
// deletes them with the extension.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by the capability tests until the MCP removal lands")
)]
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
// Nothing in this module calls these four items since the MCP wiring
// was removed; the capability tests and the tracked
// `.omp/extensions/mx-omp.ts` copy still consume them, so the non-test
// build sees them as dead until the rest of the MCP support lands and
// deletes them with the extension.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by the capability tests until the MCP removal lands")
)]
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

/// Marker identifying the extension text this binary would write. The hash
/// covers the template and the injected capability rule — the two things that
/// change the text — and nothing else.
// Nothing in this module calls these four items since the MCP wiring
// was removed; the capability tests and the tracked
// `.omp/extensions/mx-omp.ts` copy still consume them, so the non-test
// build sees them as dead until the rest of the MCP support lands and
// deletes them with the extension.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "consumed by the capability tests until the MCP removal lands")
)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_committed_extension_carries_the_rule() {
        let tracked = include_str!("../../../.omp/extensions/mx-omp.ts");
        assert!(tracked.contains(&capability_rule_paragraph()));
    }

    #[test]
    fn omp_spawn_plan_isolates_the_session_directory() {
        use crate::harness::ctx::HarnessDriver as _;
        let root = crate::util::TempRoot::new("omp-plan");
        let policy = crate::policy::ToolPolicy::all();
        let ctx = HarnessCtx {
            worker: "w",
            parent: "p",
            root: root.path(),
            dir: root.path(),
            socket: "mx",
            policy: &policy,
            session: "mx-w",
            resume: false,
            fresh: false,
        };
        let plan = Driver.spawn_plan(&ctx).unwrap();
        assert_eq!(plan.args.first().map(String::as_str), Some("--session-dir"));
        assert_eq!(
            plan.args[1],
            omp_session_dir(root.path(), "mx-w").display().to_string()
        );
        assert!(!plan.args.contains(&"--continue".to_string()), "{:?}", plan.args);
        let resumed = Driver
            .spawn_plan(&HarnessCtx {
                resume: true,
                ..ctx
            })
            .unwrap();
        assert!(
            resumed.args.contains(&"--continue".to_string()),
            "{:?}",
            resumed.args
        );
    }
}
