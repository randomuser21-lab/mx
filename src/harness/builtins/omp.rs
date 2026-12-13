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
    // adding to it, and mx installs no extension that could read `MX_BRIEF`:
    // the brief reaches an OMP worker through the `<!-- mx:begin -->` block
    // `mx install omp` writes into AGENTS.md, which OMP reads itself.
    brief_args: &[],
    // A restart resumes this worker's own session directory (set by the
    // driver's spawn plan) with --continue.
    resume_args: &["--continue"],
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
        let args = vec!["--session-dir".to_string(), dir.display().to_string()];
        // `--continue` is OMP's configured `resume_args`, not a plan argument:
        // the resume rule then lives in one place (the config table every
        // harness shares) instead of being a special case keyed on the name.
        Ok(SpawnPlan { args })
    }

    fn continues_conversation(&self) -> bool {
        // The per-worker session directory plus `resume_args`' `--continue`
        // reloads this worker's last conversation.
        true
    }

    fn session_state_dir(&self, root: &Path, session: &str) -> Option<PathBuf> {
        Some(omp_session_dir(root, session))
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
        let ctx = HarnessCtx {
            worker: "w",
            root: root.path(),
            dir: root.path(),
            session: "mx-w",
        };
        let plan = Driver.spawn_plan(&ctx).unwrap();
        assert_eq!(plan.args.first().map(String::as_str), Some("--session-dir"));
        assert_eq!(
            plan.args[1],
            omp_session_dir(root.path(), "mx-w").display().to_string()
        );
        assert!(!plan.args.contains(&"--continue".to_string()), "{:?}", plan.args);
        // --continue is the configured resume_args, so the plan stays the same
        // on a resume: one source for the resume rule.
        assert_eq!(Driver.spawn_plan(&ctx).unwrap().args, plan.args);
        assert_eq!(SPEC.resume_args, ["--continue"]);
        assert!(Driver.continues_conversation());
        assert_eq!(
            Driver.session_state_dir(root.path(), "mx-w"),
            Some(omp_session_dir(root.path(), "mx-w"))
        );
    }
}
