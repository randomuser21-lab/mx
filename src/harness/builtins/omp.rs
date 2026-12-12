//! OMP: the launch spec and the driver.
//!
//! A worker is controlled through the mx CLI only: mx installs no extension
//! into `.omp/`. What lives here is the launch spec (`--model=`, the model
//! catalog command), the spawn plan, which creates the per-worker session
//! directory, and the `mx install` hook.
use std::path::{Path, PathBuf};

use crate::config::instructions::install_result;
use crate::harness::ctx::{HarnessCtx, HarnessDriver, SpawnPlan};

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
        // The project instruction block and nothing else.
        install_result(root, vec![], "AGENTS.md")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
