//! The harness layer: one identity enum plus one driver per built-in
//! integration.
//!
//! Before this module every harness concern was a `match` on the harness name
//! repeated across `mcpconfig.rs`, `worker.rs` and `main.rs`: adding a harness
//! meant finding all of them. Here a built-in is one [`HarnessKind`] arm plus
//! one [`HarnessDriver`], and the shared machinery asks the trait instead of
//! comparing names.

use crate::mcpconfig::McpSetup;
use crate::policy::ToolPolicy;
use std::path::{Path, PathBuf};

/// Identity of a configured harness name.
///
/// `Custom` is a real answer, not a fallback to hide: a harness named
/// `company` is neither OMP nor a built-in, and must not inherit OMP flags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HarnessKind {
    Claude,
    Codex,
    Prime,
    Omp,
    Pi,
    Custom,
}

const BUILTINS: [&str; 5] = ["claude", "codex", "prime", "omp", "pi"];

impl HarnessKind {
    /// The built-in a configured name wraps.
    ///
    /// Exact names first. Configured aliases such as `prime-fast` or
    /// `codex_agent` are named after the built-in they wrap, so they resolve to
    /// it; matching happens only at a word boundary, because a substring match
    /// turned a custom harness such as `company` into `omp` and gave it OMP
    /// flags.
    pub fn from_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if let Some(kind) = Self::exact(&lower) {
            return kind;
        }
        for known in BUILTINS {
            let prefixed = lower
                .strip_prefix(known)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'));
            let suffixed = lower
                .strip_suffix(known)
                .is_some_and(|rest| rest.ends_with('-') || rest.ends_with('_'));
            if prefixed || suffixed {
                return Self::exact(known).expect("BUILTINS only holds known names");
            }
        }
        Self::Custom
    }

    fn exact(lower: &str) -> Option<Self> {
        match lower {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "prime" => Some(Self::Prime),
            "omp" => Some(Self::Omp),
            "pi" => Some(Self::Pi),
            _ => None,
        }
    }

    /// The built-in's canonical name, or `""` for a custom harness.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Prime => "prime",
            Self::Omp => "omp",
            Self::Pi => "pi",
            Self::Custom => "",
        }
    }

    /// True for OMP only, alias included. Kept exact: OMP is the built-in whose
    /// conversations live in a directory of their own, so a resume must not
    /// resend the task and a forgotten worker must drop that directory.
    pub fn is_omp(self) -> bool {
        matches!(self, Self::Omp)
    }

    /// True for Codex only, alias included. Used where the Codex UI itself is
    /// the concern (doctor checks the flags that keep its pane observable),
    /// never for status decisions: those ask [`HarnessKind::status_source`].
    pub fn is_codex(self) -> bool {
        matches!(self, Self::Codex)
    }

    /// Where this harness reports its real state. Every path that needs the
    /// Prime daemon (spawn discovery, refresh, wait, restore) asks this rather
    /// than comparing names, so a configured alias such as `prime-fast` counts.
    pub fn status_source(self) -> StatusSource {
        self.driver().status_source()
    }

    pub fn driver(self) -> &'static dyn HarnessDriver {
        match self {
            Self::Claude => &CLAUDE,
            Self::Codex => &CODEX,
            Self::Prime => &PRIME,
            Self::Omp => &OMP,
            Self::Pi => &PI,
            Self::Custom => &CUSTOM,
        }
    }
}

/// Everything a driver may read about the worker it is wiring. Borrowed: a
/// spawn builds one and passes it to each hook.
pub struct HarnessCtx<'a> {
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
    pub fn new<'a>(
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
    /// never pays for `current_exe`.
    pub fn mx(&self) -> String {
        crate::mcpconfig::mx_binary().display().to_string()
    }
}

/// The argv a driver contributes to a spawn. A driver that must also write a
/// file does so while building the plan (Codex writes its trust profile, OMP
/// creates its session directory): a spawn owns those writes.
#[derive(Default)]
pub struct SpawnPlan {
    /// Placed after the MCP arguments and before the brief: `resume_args`
    /// replace the task prompt, so anything that must precede the prompt has to
    /// ride here.
    pub args: Vec<String>,
}

/// Where a harness reports its real state. tmux knows whether the pane is
/// alive; a daemon-backed harness also has a session roster that knows it is
/// still thinking.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StatusSource {
    Tmux,
    PrimeRoster,
}

/// One built-in integration. Every hook has a default that means "nothing
/// special", so a driver only writes the parts its harness actually needs.
///
/// `Sync` is required to hand out `&'static dyn HarnessDriver`.
pub trait HarnessDriver: Sync {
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
            "`mx install {}` is not supported yet (claude, codex, prime, pi and omp only)",
            crate::util::display_safe(&name.to_ascii_lowercase(), false)
        ))
    }

    /// Which source decides whether a worker of this harness is finished.
    fn status_source(&self) -> StatusSource {
        StatusSource::Tmux
    }
}

/// Directory holding one worker's OMP conversations, keyed by its tmux session
/// name. The prefix and slug are already validated, so the path stays simple.
pub fn omp_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("omp")
        .join("sessions")
        .join(session)
}

struct ClaudeDriver;
struct CodexDriver;
struct PrimeDriver;
struct OmpDriver;
struct PiDriver;
/// A harness mx knows nothing about: no MCP entry, no extra arguments, tmux is
/// the only truth about its state.
struct CustomDriver;

static CLAUDE: ClaudeDriver = ClaudeDriver;
static CODEX: CodexDriver = CodexDriver;
static PRIME: PrimeDriver = PrimeDriver;
static OMP: OmpDriver = OmpDriver;
static PI: PiDriver = PiDriver;
static CUSTOM: CustomDriver = CustomDriver;

impl HarnessDriver for OmpDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::omp_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Omp)
    }

    fn spawn_plan(&self, ctx: &HarnessCtx) -> Result<SpawnPlan, String> {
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
}

impl HarnessDriver for CodexDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::codex_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Codex)
    }

    fn spawn_plan(&self, ctx: &HarnessCtx) -> Result<SpawnPlan, String> {
        // Codex asks "Trust this folder?" on a directory it has not seen and
        // stops there. The prompt only disappears when the trust entry is in an
        // effective config layer, so the launch owns writing it.
        crate::mcpconfig::write_codex_profile(ctx.root, ctx.worker, ctx.dir)?;
        Ok(SpawnPlan::default())
    }
}

impl HarnessDriver for PrimeDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::prime_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Prime)
    }

    fn status_source(&self) -> StatusSource {
        StatusSource::PrimeRoster
    }
}

/// Claude and Pi need no extra launch arguments: their wiring lives entirely in
/// [`HarnessDriver::setup_mcp`] and [`HarnessDriver::install`]. Custom harnesses
/// get the defaults by construction, which is the point: mx knows nothing about
/// them and must not invent flags.
impl HarnessDriver for ClaudeDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::claude_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Claude)
    }
}

impl HarnessDriver for PiDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::pi_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Pi)
    }
}

impl HarnessDriver for CustomDriver {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_alias_resolves_to_its_builtin() {
        for (name, kind) in [
            ("claude", HarnessKind::Claude),
            ("codex", HarnessKind::Codex),
            ("prime", HarnessKind::Prime),
            ("omp", HarnessKind::Omp),
            ("pi", HarnessKind::Pi),
            ("prime-agent", HarnessKind::Prime),
            ("prime-fast", HarnessKind::Prime),
            ("codex-fast", HarnessKind::Codex),
            ("fast-codex", HarnessKind::Codex),
            ("omp_fast", HarnessKind::Omp),
            ("Pi-Thing", HarnessKind::Pi),
            // The boundary rule also accepts a built-in as the prefix, which is
            // what the pre-refactor classifier did: `pi-an` was Pi, not custom.
            ("pi-an", HarnessKind::Pi),
        ] {
            assert_eq!(HarnessKind::from_name(name), kind, "{name}");
            assert_eq!(
                HarnessKind::from_name(&name.to_ascii_uppercase()),
                kind,
                "{name}"
            );
        }
    }

    #[test]
    fn a_custom_harness_stays_custom() {
        // A substring match turned `company` into OMP and handed it OMP flags.
        for name in ["company", "pilot", "pix", "code", "primes"] {
            assert_eq!(HarnessKind::from_name(name), HarnessKind::Custom, "{name}");
        }
        // The wrong classification also carried the wrong status source: a
        // custom harness must never wait on the Prime daemon roster.
        assert_eq!(HarnessKind::Custom.status_source(), StatusSource::Tmux);
        assert_eq!(HarnessKind::Prime.status_source(), StatusSource::PrimeRoster);
        assert!(!HarnessKind::Custom.is_omp());
        assert!(HarnessKind::Omp.is_omp());
        assert_eq!(HarnessKind::Custom.as_str(), "");
    }
}
