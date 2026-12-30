//! The types a driver reads and returns: the spawn context, the plan, and the
//! capability enums, plus the [`HarnessDriver`] trait itself.

use std::path::{Path, PathBuf};

/// Everything a driver may read about the worker it is wiring. Borrowed: a
/// spawn builds one and passes it to each hook.
pub(crate) struct HarnessCtx<'a> {
    /// This worker's own name. The parent link and the tmux socket are not
    /// here: a driver contributes argv to a launch, and both of those reach
    /// the worker through its environment, not through its command line.
    pub worker: &'a str,
    pub root: &'a Path,
    /// The worker's working directory, for harnesses that resolve
    /// configuration relative to where they start.
    pub dir: &'a Path,
    /// Durable tmux session name, used to isolate per-worker state.
    pub session: &'a str,
    /// The harness's configured `command`. A wrapper with a command line of its
    /// own may refuse flags that the built-in takes: see [`is_command`].
    pub command: &'a str,
    /// The harness's configured `args`: a user may already choose the
    /// conversation there, and two such flags contradict each other.
    pub args: &'a [String],
    /// Id mx chose for this worker's conversation. Empty when there is none to
    /// use: an older record, or `resume_args` that choose the conversation.
    pub conversation: &'a str,
    /// Continue that conversation rather than start it.
    pub resume: bool,
}

/// The argv a driver contributes to a spawn. A driver that must also write a
/// file does so while building the plan (Codex writes its trust profile, OMP
/// creates its session directory): a spawn owns those writes.
#[derive(Default)]
pub(crate) struct SpawnPlan {
    /// Placed after the model flags and before the brief: `resume_args`
    /// replace the task prompt, so anything that must precede the prompt has to
    /// ride here.
    pub args: Vec<String>,
}

/// Whether the conversation of a worker can be continued.
pub(crate) enum Saved {
    Yes,
    /// The harness continues it when it exists and starts it otherwise, and mx
    /// cannot tell which: the prompt has to carry the task again.
    Unknown,
    /// Why not, for the warning.
    No(&'static str),
}

/// Whether the configured `command` is the program `program`, at whatever path.
pub(super) fn is_command(command: &str, program: &str) -> bool {
    command.trim().rsplit('/').next() == Some(program)
}

/// Whether `args` already carry one of `flags`, as `--flag` or `--flag=value`.
pub(super) fn has_flag(args: &[String], flags: &[&str]) -> bool {
    args.iter()
        .any(|arg| flags.contains(&arg.split('=').next().unwrap_or(arg)))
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
    /// Arguments and files this harness needs to start.
    fn spawn_plan(&self, _ctx: &HarnessCtx<'_>) -> Result<SpawnPlan, String> {
        Ok(SpawnPlan::default())
    }

    /// How the spawn hands the task over. The default is the task as an
    /// argument; a driver overrides it for a harness with no prompt argument.
    fn task_delivery(&self) -> TaskDelivery {
        TaskDelivery::Argv
    }

    /// Whether the harness's pane needs tmux extended keys. It is exactly the
    /// delivery axis: a harness that receives its task as keystrokes loses a
    /// modified Enter without them, and one that gets the task in argv pays for
    /// keys it never uses. Derived rather than declared, because two bits kept
    /// in step by hand is the one place where being wrong is silent.
    /// The default is false; a keys-delivery driver overrides it.
    fn needs_extended_keys(&self) -> bool {
        self.task_delivery() == TaskDelivery::Keys
    }

    /// Whether the conversation in `ctx` can be continued, for a harness
    /// without `resume_args`. The default is a harness that cannot: a restart
    /// is then a new conversation and the task is delivered again.
    fn saved_conversation(&self, _ctx: &HarnessCtx<'_>) -> Saved {
        Saved::No("this harness cannot resume a conversation")
    }

    /// Whether two workers in these directories share the pool the built-in
    /// `resume_args` pick the latest conversation from. A harness with one
    /// directory per worker shares nothing.
    fn shares_conversations(&self, _dir: &Path, _other: &Path) -> bool {
        false
    }

    /// Remove the per-worker files this harness owns, by their derived names.
    ///
    /// The sibling of [`session_state_dir`](Self::session_state_dir) for files
    /// rather than directories, and the reason `worker/kill.rs` does not need a
    /// `match` on the harness name: a forget asks the driver whose files they
    /// are. Every implementation must be a no-op when the file is absent, and
    /// must never touch a shared config the user owns.
    fn purge_per_worker(&self, _root: &Path, _worker: &str) -> Result<(), String> {
        Ok(())
    }

    /// The per-worker directory this harness keeps conversations in, when it
    /// isolates one directory per worker. The spawn plan creates it and
    /// `mx worker kill --forget` removes it, so a successor reusing the worker
    /// (and session) name cannot resume its predecessor's conversation. The
    /// default is `None`: the harness has no directory of its own.
    fn session_state_dir(&self, _root: &Path, _session: &str) -> Option<PathBuf> {
        None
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
