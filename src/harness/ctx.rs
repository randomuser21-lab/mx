//! The types a driver reads and returns: the spawn context, the plan, and the
//! capability enums, plus the [`HarnessDriver`] trait itself.

use super::builtins::builtin_names;
use crate::mcpconfig::McpSetup;
use crate::policy::ToolPolicy;
use std::path::{Path, PathBuf};

/// Everything a driver may read about the worker it is wiring. Borrowed: a
/// spawn builds one and passes it to each hook.
pub(crate) struct HarnessCtx<'a> {
    /// This worker's own name; `parent` is the worker that spawned it. They
    /// must stay distinct: `message_parent` targets the parent, `spawn_worker`
    /// records this worker as the parent of its children.
    pub worker: &'a str,
    pub parent: &'a str,
    pub root: &'a Path,
    /// The worker's working directory, for harnesses that resolve
    /// configuration relative to where they start.
    pub dir: &'a Path,
    /// The tmux socket the worker lives on. Harnesses that do not document
    /// environment inheritance get it in argv so nested calls cannot drift to
    /// another server.
    pub socket: &'a str,
    pub policy: &'a ToolPolicy,
    /// Durable tmux session name, used to isolate per-worker state.
    pub session: &'a str,
    pub resume: bool,
    /// A resume that must not reuse the saved conversation.
    pub fresh: bool,
}

impl HarnessCtx<'_> {
    /// The context MCP wiring needs. `session`, `resume` and `fresh` are only
    /// meaningful while launching, so they stay empty here.
    pub(crate) fn new<'a>(
        root: &'a Path,
        worker: &'a str,
        parent: &'a str,
        dir: &'a Path,
        socket: &'a str,
        policy: &'a ToolPolicy,
    ) -> HarnessCtx<'a> {
        HarnessCtx {
            worker,
            parent,
            root,
            dir,
            socket,
            policy,
            session: "",
            resume: false,
            fresh: false,
        }
    }

    /// The mx binary path. Resolved lazily so a driver that does not need it
    /// never pays for `current_exe`. Deliberately a method: drivers call it on
    /// the context they were handed, and `clippy::unused_self` is allowed here.
    #[allow(clippy::unused_self)]
    pub(crate) fn mx(&self) -> String {
        crate::mcpconfig::mx_binary().display().to_string()
    }
}

/// The argv a driver contributes to a spawn. A driver that must also write a
/// file does so while building the plan (Codex writes its trust profile, OMP
/// creates its session directory): a spawn owns those writes.
#[derive(Default)]
pub(crate) struct SpawnPlan {
    /// Placed after the MCP arguments and before the brief: `resume_args`
    /// replace the task prompt, so anything that must precede the prompt has to
    /// ride here.
    pub args: Vec<String>,
}

/// How a freshly spawned worker receives its task.
///
/// `Keys` exists because two harnesses reject a positional prompt on their
/// command line (free-pi's own parser refuses any flag it does not know). mx then types the
/// task into the TUI once the pane has painted, which is the only delivery
/// those two offer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TaskDelivery {
    Argv,
    Keys,
}

/// Where a harness records that the user signed in, and how to fix it when it
/// has not. `mx doctor` prints this next to the binary check: a harness that is
/// installed but signed out starts a worker that can only ask for a login.
#[derive(Clone, Debug)]
pub(crate) struct LoginCheck {
    pub path: PathBuf,
    pub hint: &'static str,
}

/// One built-in integration. Every hook has a default that means "nothing
/// special", so a driver only writes the parts its harness actually needs.
///
/// `Sync` is required to hand out `&'static dyn HarnessDriver`.
pub(crate) trait HarnessDriver: Sync {
    /// Arguments and files this harness needs to start, beyond MCP wiring.
    fn spawn_plan(&self, _ctx: &HarnessCtx) -> Result<SpawnPlan, String> {
        Ok(SpawnPlan::default())
    }

    /// Prepare the MCP wiring for one session of this harness.
    fn setup_mcp(&self, _ctx: &HarnessCtx) -> Result<McpSetup, String> {
        Ok(McpSetup {
            args: vec![],
            files: vec![],
        })
    }

    /// Write the integration into the harness's own configuration.
    fn install(&self, name: &str, _root: &Path) -> Result<Vec<PathBuf>, String> {
        Err(format!(
            "`mx install {}` is not supported yet ({} only)",
            crate::util::display_safe(&name.to_ascii_lowercase(), false),
            builtin_names()
        ))
    }

    /// How the spawn hands the task over. The default is the task as an
    /// argument; a driver overrides it for a harness with no prompt argument.
    fn task_delivery(&self) -> TaskDelivery {
        TaskDelivery::Argv
    }

    /// Whether the harness's pane needs tmux extended keys: a harness that
    /// receives its task as keystrokes loses a modified Enter without them.
    /// The default is false; a keys-delivery driver overrides it.
    fn needs_extended_keys(&self) -> bool {
        false
    }

    /// A resume normally relies on the harness restoring its own conversation,
    /// so the task is not sent twice. A harness whose `--continue` opens a new
    /// chat when its history is not local has to be re-tasked on restart.
    fn retypes_task_on_resume(&self) -> bool {
        false
    }

    /// A typed task keeps its newlines by default; mx sends it as one bracketed
    /// paste. A driver whose editor can wedge in paste mode says no, and the
    /// task goes in as a single line instead.
    fn multiline_keys(&self) -> bool {
        true
    }

    /// A harness that takes the first Enter needs no second one. Raise this for
    /// a TUI that ignores Enter for the seconds after it paints: the editor
    /// discards a control character it cannot bind and an empty composer
    /// ignores Enter, so extra presses are free.
    fn submit_presses(&self) -> u8 {
        2
    }

    /// Where this harness keeps its credentials, for `mx doctor`.
    fn login_check(&self) -> Option<LoginCheck> {
        None
    }
}
