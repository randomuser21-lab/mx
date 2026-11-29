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
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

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
    Freepi,
    Freebuff,
    Fx,
    Jcode,
    Opencode,
    Unharnessed,
    Custom,
}

const BUILTINS: [&str; 11] = [
    "claude",
    "codex",
    "prime",
    "omp",
    "pi",
    "freepi",
    "freebuff",
    "fx",
    "jcode",
    "opencode",
    "unharnessed",
];

impl HarnessKind {
    /// The built-in a configured name wraps.
    ///
    /// Exact names first. Configured aliases such as `prime-fast` or
    /// `codex_agent` are named after the built-in they wrap, so they resolve to
    /// it; matching happens only at a word boundary, because a substring match
    /// turned a custom harness such as `company` into `omp` and gave it OMP
    /// flags. Nothing declares such a name an alias, so it warns once: a
    /// custom harness that happens to be called `omp-local` would otherwise
    /// inherit OMP's flags in silence.
    pub fn from_name(name: &str) -> Self {
        // Hot path: an exact built-in name. `eq_ignore_ascii_case` matches
        // without the `to_ascii_lowercase` allocation this used to do for
        // every worker on every dashboard tick, and it returns before the
        // alias scan below.
        if let Some(kind) = Self::exact(name) {
            return kind;
        }
        // Alias by naming convention (`prime-fast`, `omp_local`): rare, and it
        // needs case-folding for the boundary scan, so the allocation lives
        // here off the hot path rather than on every call.
        let lower = name.to_ascii_lowercase();
        for known in BUILTINS {
            let prefixed = lower
                .strip_prefix(known)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'));
            let suffixed = lower
                .strip_suffix(known)
                .is_some_and(|rest| rest.ends_with('-') || rest.ends_with('_'));
            if prefixed || suffixed {
                let kind = Self::exact(known).expect("BUILTINS only holds known names");
                warn_undeclared_alias(name, kind);
                return kind;
            }
        }
        Self::Custom
    }

    fn exact(name: &str) -> Option<Self> {
        // Allocation-free, case-insensitive exact match. The `eq` closure lets
        // each arm read as a plain name while still folding case.
        let eq = |candidate: &str| name.eq_ignore_ascii_case(candidate);
        if eq("claude") {
            Some(Self::Claude)
        } else if eq("codex") {
            Some(Self::Codex)
        } else if eq("prime") {
            Some(Self::Prime)
        } else if eq("omp") {
            Some(Self::Omp)
        } else if eq("pi") {
            Some(Self::Pi)
        // free-pi is a Pi fork, but it parses its own argv before Pi ever
        // sees it, so it is not Pi and must not inherit Pi's launch flags.
        } else if eq("freepi") || eq("free-pi") || eq("free_pi") {
            Some(Self::Freepi)
        } else if eq("freebuff") {
            Some(Self::Freebuff)
        } else if eq("fx") {
            Some(Self::Fx)
        } else if eq("jcode") || eq("j-code") || eq("j_code") {
            Some(Self::Jcode)
        } else if eq("opencode") || eq("open-code") || eq("open_code") {
            Some(Self::Opencode)
        } else if eq("unharnessed") || eq("un-harnessed") || eq("un_harnessed") {
            Some(Self::Unharnessed)
        } else {
            None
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
            Self::Freepi => "freepi",
            Self::Freebuff => "freebuff",
            Self::Fx => "fx",
            Self::Jcode => "jcode",
            Self::Opencode => "opencode",
            Self::Unharnessed => "unharnessed",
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

    /// How a worker of this harness receives its task.
    pub fn task_delivery(self) -> TaskDelivery {
        self.driver().task_delivery()
    }

    /// Whether a restart must hand the task over again because the harness
    /// cannot be trusted to have restored its conversation.
    pub fn retypes_task_on_resume(self) -> bool {
        self.driver().retypes_task_on_resume()
    }

    /// Whether a typed task may keep its newlines.
    pub fn multiline_keys(self) -> bool {
        self.driver().multiline_keys()
    }

    /// How many Enter presses a typed task gets before mx stops trying.
    pub fn submit_presses(self) -> u8 {
        self.driver().submit_presses()
    }

    /// The login marker `mx doctor` reports, if this harness has one.
    pub fn login_check(self) -> Option<LoginCheck> {
        self.driver().login_check()
    }

    pub fn driver(self) -> &'static dyn HarnessDriver {
        match self {
            Self::Claude => &CLAUDE,
            Self::Codex => &CODEX,
            Self::Prime => &PRIME,
            Self::Omp => &OMP,
            Self::Pi => &PI,
            Self::Freepi => &FREEPI,
            Self::Freebuff => &FREEBUFF,
            Self::Fx => &FX,
            Self::Jcode => &JCODE,
            Self::Opencode => &OPENCODE,
            Self::Unharnessed => &UNHARNESSED,
            Self::Custom => &CUSTOM,
        }
    }
}

/// A configured name that resolves to a built-in only by naming convention
/// (`prime-fast`, `omp_local`) is an alias nobody declared: a custom harness
/// with that name silently inherits the built-in's launch flags and status
/// source. Warn once per name per process, because `from_name` runs for every
/// worker of every list.
fn warn_undeclared_alias(name: &str, kind: HarnessKind) {
    static SEEN: LazyLock<Mutex<HashSet<String>>> =
        LazyLock::new(|| Mutex::new(HashSet::new()));
    let Ok(mut seen) = SEEN.lock() else {
        return;
    };
    if !seen.insert(name.to_string()) {
        return;
    }
    crate::log::warning(
        "harness",
        &format!(
            "`{}` is not a built-in name but resolves to `{}`: a custom harness with that name inherits its flags and status source",
            crate::util::display_safe(name, false),
            kind.as_str()
        ),
    );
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

/// How a freshly spawned worker receives its task.
///
/// `Keys` exists because two harnesses reject a positional prompt on their
/// command line (free-pi's own parser refuses any flag it does not know,
/// freebuff's argument is restricted to `login`/`doctor`). mx then types the
/// task into the TUI once the pane has painted, which is the only delivery
/// those two offer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskDelivery {
    Argv,
    Keys,
}

/// Where a harness records that the user signed in, and how to fix it when it
/// has not. `mx doctor` prints this next to the binary check: a harness that is
/// installed but signed out starts a worker that can only ask for a login.
#[derive(Clone, Debug)]
pub struct LoginCheck {
    pub path: PathBuf,
    pub hint: &'static str,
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
            "`mx install {}` is not supported yet ({} only)",
            crate::util::display_safe(&name.to_ascii_lowercase(), false),
            BUILTINS.join(", ")
        ))
    }

    /// Which source decides whether a worker of this harness is finished.
    fn status_source(&self) -> StatusSource {
        StatusSource::Tmux
    }

    /// How the spawn hands the task over. The default is the task as an
    /// argument; a driver overrides it for a harness with no prompt argument.
    fn task_delivery(&self) -> TaskDelivery {
        TaskDelivery::Argv
    }

    /// A resume normally relies on the harness restoring its own conversation,
    /// so the task is not sent twice. Freebuff's `--continue` opens a new chat
    /// when its history is not local, so a restart there has to be re-tasked.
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

/// Every per-worker path a harness persists under the project state directory.
///
/// A sandboxed worker gets `.mx` read-only (its record and its
/// policy must stay out of reach), so a harness that writes there fails on its
/// first write: OMP logged `EROFS` on every conversation write and never
/// started. The sandbox re-binds exactly these directories writable, which is
/// why this list has to stay in one place: a harness added here is a harness
/// that works sandboxed, and a harness that persists nothing is not listed at
/// all.
pub fn state_paths(root: &Path, session: &str) -> Vec<PathBuf> {
    vec![
        omp_session_dir(root, session),
        jcode_socket_dir(root, session),
        unharnessed_session_dir(root, session),
    ]
}

/// Directory holding one worker's OMP conversations, keyed by its tmux session
/// name. The prefix and slug are already validated, so the path stays simple.
pub fn omp_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("omp")
        .join("sessions")
        .join(session)
}

/// Directory holding one worker's Unharnessed conversations, keyed by its
/// tmux session name. Unharnessed otherwise stores every conversation of a
/// project in one place, so `--continue` would resume whichever worker last
/// wrote there; a dedicated directory isolates this worker from its siblings.
pub fn unharnessed_session_dir(root: &Path, session: &str) -> PathBuf {
    crate::util::project_state_dir(root)
        .join("unharnessed")
        .join("sessions")
        .join(session)
}

/// The daemon socket jcode binds for one worker.
///
/// jcode dials a shared daemon socket by default, and that daemon owns MCP
/// servers: the first client's environment (its MX_AGENT) would become every
/// later worker's identity. A socket of its own gives each worker a daemon
/// that inherited that worker's environment, and the daemon survives a client
/// restart on the same path.
fn jcode_socket(root: &Path, session: &str) -> PathBuf {
    let slug = crate::util::slugify(&crate::mcpconfig::session_key(session, root));
    let name = format!("{slug}.sock");
    let in_state = crate::util::project_state_dir(root)
        .join("jcode")
        .join(&name);
    // A Unix socket path is capped at 108 bytes (sun_path). A deep project
    // root plus a long worker name overflows it, so fall back to a short
    // per-worker directory outside the project: `<runtime or tmp>` plus
    // `mx-jcode-<uid>-<hash>` names the worker, so two sandboxed jcode
    // workers never share one daemon (and one identity).
    if in_state.as_os_str().len() > 96 {
        let key = crate::util::fnv1a(&format!("{}:{}", root.display(), session));
        let runtime = crate::sandbox::runtime_dir();
        let base = if runtime.is_empty() {
            std::env::temp_dir()
        } else {
            PathBuf::from(runtime)
        };
        let dir = base.join(format!("mx-jcode-{}-{:x}", crate::sandbox::uid(), key));
        // The worker slug in `name` can be long enough to push the socket past
        // the same sun_path cap this fallback exists for. Hash it down rather
        // than truncate the path: a cut path could collide or lose the `.sock`
        // suffix jcode needs.
        let file = if dir.join(&name).as_os_str().len() > 96 {
            format!("{:x}.sock", crate::util::fnv1a(&name))
        } else {
            name
        };
        return dir.join(file);
    }
    in_state
}

/// The directory holding that socket, created on the host by the spawn and
/// re-bound writable inside a sandbox (see [`state_paths`]).
fn jcode_socket_dir(root: &Path, session: &str) -> PathBuf {
    jcode_socket(root, session)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| crate::util::project_state_dir(root).join("jcode"))
}

struct ClaudeDriver;
struct CodexDriver;
struct PrimeDriver;
struct OmpDriver;
struct PiDriver;
struct FreepiDriver;
struct FreebuffDriver;
struct FxDriver;
struct JcodeDriver;
struct OpencodeDriver;
struct UnharnessedDriver;
/// A harness mx knows nothing about: no MCP entry, no extra arguments, tmux is
/// the only truth about its state.
struct CustomDriver;

static CLAUDE: ClaudeDriver = ClaudeDriver;
static CODEX: CodexDriver = CodexDriver;
static PRIME: PrimeDriver = PrimeDriver;
static OMP: OmpDriver = OmpDriver;
static PI: PiDriver = PiDriver;
static FREEPI: FreepiDriver = FreepiDriver;
static FREEBUFF: FreebuffDriver = FreebuffDriver;
static FX: FxDriver = FxDriver;
static JCODE: JcodeDriver = JcodeDriver;
static OPENCODE: OpencodeDriver = OpencodeDriver;
static UNHARNESSED: UnharnessedDriver = UnharnessedDriver;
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

impl HarnessDriver for FreebuffDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::freebuff_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Freebuff)
    }

    fn task_delivery(&self) -> TaskDelivery {
        // `freebuff <prompt>` is refused: the positional argument only accepts
        // `login` or `doctor`. The task has to be typed into its TUI.
        TaskDelivery::Keys
    }

    fn retypes_task_on_resume(&self) -> bool {
        // `--continue` is accepted but freebuff restored no history in testing:
        // it opened an empty chat, so the restarted worker would sit idle.
        true
    }

    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            path: crate::mcpconfig::freebuff_credentials_path(),
            hint: "run `freebuff login`, or start `freebuff` once and press enter",
        })
    }
}

impl HarnessDriver for FreepiDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::freepi_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Freepi)
    }

    fn task_delivery(&self) -> TaskDelivery {
        // free-pi's own argv parser treats anything but its documented flags as
        // an unknown argument and exits, so Pi's positional prompt (and
        // `--append-system-prompt`, and `-e`) never reach Pi.
        TaskDelivery::Keys
    }

    fn multiline_keys(&self) -> bool {
        // free-pi's editor buffers every key after a bracketed-paste start until
        // it sees the end marker, and the paste tmux sends here never delivers
        // one: the editor then swallows the Enter and the task stays in the
        // composer. A single-line payload skips the paste path entirely.
        false
    }

    fn submit_presses(&self) -> u8 {
        // Measured on free-pi 0.6.25: the first Enter that lands after the TUI
        // paints is dropped (free-pi relaunches itself, and input reaching the
        // previous process goes nowhere), and submission arrived around seven
        // seconds after the spawn. Ten presses at 1.1 s cover that window with
        // margin; every one after the successful submit is a no-op.
        10
    }

    fn login_check(&self) -> Option<LoginCheck> {
        Some(LoginCheck {
            path: crate::mcpconfig::freepi_agent_dir().join("credentials.json"),
            hint: "run `npx free-pi-cli@latest` once and sign in with GitHub",
        })
    }
}
impl HarnessDriver for FxDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::fx_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Fx)
    }
}

impl HarnessDriver for JcodeDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::jcode_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Jcode)
    }

    fn spawn_plan(&self, ctx: &HarnessCtx) -> Result<SpawnPlan, String> {
        // The path comes from `jcode_socket`, which is also what the sandbox
        // re-binds writable (see `state_paths`): the socket's directory must
        // exist on the host before jcode binds it, and be writable inside the
        // sandbox, or the daemon never starts.
        let socket = jcode_socket(ctx.root, ctx.session);
        let dir = socket.parent().expect("a .sock path has a parent");
        crate::util::ensure_dir(dir).map_err(|e| {
            format!(
                "cannot create Jcode socket directory {}: {}",
                crate::util::display_safe(&dir.display().to_string(), false),
                crate::util::display_safe(&e.to_string(), false)
            )
        })?;
        Ok(SpawnPlan {
            args: vec!["--socket".into(), socket.display().to_string()],
        })
    }

    fn task_delivery(&self) -> TaskDelivery {
        // jcode takes no positional message; `jcode run` streams one answer
        // and exits. The task has to be typed into its TUI.
        TaskDelivery::Keys
    }

    fn retypes_task_on_resume(&self) -> bool {
        // A restart starts a fresh client (jcode has no usable resume flag),
        // so the saved conversation is not reloaded: the task must be typed
        // again or the restarted worker would sit idle.
        true
    }

    fn login_check(&self) -> Option<LoginCheck> {
        // `jcode auth status` reads the same store it writes on login.
        Some(LoginCheck {
            path: crate::util::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".jcode")
                .join("auth.json"),
            hint: "run `jcode login` and pick a provider, or set an API key",
        })
    }
}

impl HarnessDriver for OpencodeDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::opencode_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Opencode)
    }

    fn task_delivery(&self) -> TaskDelivery {
        // `opencode <text>` reads the text as the directory to start in, and
        // `opencode run <text>` streams one answer and exits. The TUI is the
        // only surface that stays open, so the task is typed into it.
        TaskDelivery::Keys
    }

    fn submit_presses(&self) -> u8 {
        // Measured on opencode 2.3.2: the TUI repaints and grabs the keyboard
        // for about a second after it starts, and the first Enter that lands
        // inside that window is dropped, leaving the task in the composer.
        // Six presses at 1.1 s cover the window; each one after the submit is
        // a no-op on an empty composer.
        6
    }

    fn retypes_task_on_resume(&self) -> bool {
        // A restart starts a fresh session (OpenCode's --session needs an id mx
        // does not record), so the task must be typed again or the restarted
        // worker would sit idle.
        true
    }

    fn login_check(&self) -> Option<LoginCheck> {
        // `opencode auth login` writes this store; it is the same one the TUI
        // reads, so an absent file means a worker can only ask for a login.
        Some(LoginCheck {
            path: crate::mcpconfig::opencode_config_home().join("auth.json"),
            hint: "run `opencode auth login` and pick a provider",
        })
    }
}

impl HarnessDriver for UnharnessedDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::unharnessed_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for(root, name, HarnessKind::Unharnessed)
    }

    fn spawn_plan(&self, ctx: &HarnessCtx) -> Result<SpawnPlan, String> {
        // Unharnessed otherwise keeps every conversation of a project in one
        // store, and `--continue` would resume whichever worker last wrote
        // there. A dedicated session directory isolates this worker from its
        // siblings, and `--continue` then reloads only this worker's history.
        let dir = unharnessed_session_dir(ctx.root, ctx.session);
        crate::util::ensure_dir(&dir).map_err(|e| {
            format!(
                "cannot create Unharnessed session directory {}: {}",
                crate::util::display_safe(&dir.display().to_string(), false),
                crate::util::display_safe(&e.to_string(), false)
            )
        })?;
        // `--continue` is the configured `resume_args`, so it replaces the
        // task prompt on a restart (and the task is not re-sent). The spawn
        // drops `resume_args` when `fresh` is set, so a fresh start never
        // reloads the old conversation; the session directory is set on every
        // launch so a resume reloads only this worker's history.
        Ok(SpawnPlan {
            args: vec!["--session-dir".to_string(), dir.display().to_string()],
        })
    }

    fn login_check(&self) -> Option<LoginCheck> {
        // `unharnessed` keeps its provider credentials in `auth.json` under
        // its agent directory; an absent file means a worker can only ask for
        // a login.
        Some(LoginCheck {
            path: crate::mcpconfig::unharnessed_agent_dir().join("auth.json"),
            hint: "run `unharnessed` once and sign in with a provider",
        })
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
            ("freepi", HarnessKind::Freepi),
            ("free-pi", HarnessKind::Freepi),
            ("free_pi", HarnessKind::Freepi),
            ("Free-Pi", HarnessKind::Freepi),
            ("freepi-fast", HarnessKind::Freepi),
            ("freebuff", HarnessKind::Freebuff),
            ("freebuff_ci", HarnessKind::Freebuff),
            ("prime-fast", HarnessKind::Prime),
            ("codex-fast", HarnessKind::Codex),
            ("fast-codex", HarnessKind::Codex),
            ("omp_fast", HarnessKind::Omp),
            ("Pi-Thing", HarnessKind::Pi),
            // The boundary rule also accepts a built-in as the prefix, which is
            // what the pre-refactor classifier did: `pi-an` was Pi, not custom.
            // Such a name is an alias by convention only, so it now warns.
            ("pi-an", HarnessKind::Pi),
            ("fx", HarnessKind::Fx),
            ("fx-ci", HarnessKind::Fx),
            ("jcode", HarnessKind::Jcode),
            ("j-code", HarnessKind::Jcode),
            ("jcode_fast", HarnessKind::Jcode),
            ("opencode", HarnessKind::Opencode),
            ("open-code", HarnessKind::Opencode),
            ("opencode_fast", HarnessKind::Opencode),
            ("unharnessed", HarnessKind::Unharnessed),
            ("un-harnessed", HarnessKind::Unharnessed),
            ("unharnessed_fast", HarnessKind::Unharnessed),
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
        assert_eq!(
            HarnessKind::Prime.status_source(),
            StatusSource::PrimeRoster
        );
        assert!(!HarnessKind::Custom.is_omp());
        assert!(HarnessKind::Omp.is_omp());
        assert_eq!(HarnessKind::Custom.as_str(), "");
    }

    #[test]
    fn a_harness_without_a_prompt_argument_receives_keys() {
        // The two free harnesses, jcode and OpenCode reject a positional
        // prompt, so the spawn has to type the task; every other built-in
        // keeps it in argv.
        assert_eq!(HarnessKind::Freepi.task_delivery(), TaskDelivery::Keys);
        assert_eq!(HarnessKind::Freebuff.task_delivery(), TaskDelivery::Keys);
        assert_eq!(HarnessKind::Jcode.task_delivery(), TaskDelivery::Keys);
        assert_eq!(HarnessKind::Opencode.task_delivery(), TaskDelivery::Keys);
        for kind in [
            HarnessKind::Claude,
            HarnessKind::Codex,
            HarnessKind::Prime,
            HarnessKind::Omp,
            HarnessKind::Pi,
            HarnessKind::Fx,
            HarnessKind::Unharnessed,
            HarnessKind::Custom,
        ] {
            assert_eq!(kind.task_delivery(), TaskDelivery::Argv, "{kind:?}");
        }
    }

    #[test]
    fn freepi_keeps_its_conversation_across_a_restart_but_freebuff_does_not() {
        // free-pi keeps sessions on disk (`--continue` reloads the newest one
        // for the directory), so re-typing the task there would duplicate it.
        assert!(!HarnessKind::Freepi.retypes_task_on_resume());
        // freebuff accepted `--continue` and still opened an empty chat, so its
        // restart must hand the task over again.
        assert!(HarnessKind::Freebuff.retypes_task_on_resume());
        // jcode and opencode have no usable resume flag: a restart starts a
        // fresh client, so the task has to be typed again or the worker idles.
        assert!(HarnessKind::Jcode.retypes_task_on_resume());
        assert!(HarnessKind::Opencode.retypes_task_on_resume());
        for kind in [
            HarnessKind::Claude,
            HarnessKind::Codex,
            HarnessKind::Prime,
            HarnessKind::Omp,
            HarnessKind::Pi,
            HarnessKind::Fx,
            HarnessKind::Unharnessed,
            HarnessKind::Custom,
        ] {
            assert!(!kind.retypes_task_on_resume(), "{kind:?}");
        }
    }

    #[test]
    fn freepi_gets_a_single_line_and_a_burst_of_enters() {
        // A bracketed paste wedges free-pi's editor, and the first Enter after
        // its TUI paints is dropped, so it needs both deviations.
        assert!(!HarnessKind::Freepi.multiline_keys());
        assert!(HarnessKind::Freepi.submit_presses() >= 3);
        for kind in [
            HarnessKind::Freebuff,
            HarnessKind::Claude,
            HarnessKind::Pi,
            HarnessKind::Unharnessed,
        ] {
            assert!(kind.multiline_keys(), "{kind:?}");
            assert_eq!(kind.submit_presses(), 2, "{kind:?}");
        }
    }

    #[test]
    fn opencode_keeps_its_multiline_task_and_presses_enter_repeatedly() {
        // OpenCode's editor takes a bracketed paste, but its TUI drops the
        // first Enter after it paints: one press left the task in the composer.
        assert!(HarnessKind::Opencode.multiline_keys());
        assert!(
            HarnessKind::Opencode.submit_presses() >= 3,
            "{}",
            HarnessKind::Opencode.submit_presses()
        );
    }

    #[test]
    fn only_the_free_harnesses_jcode_and_opencode_report_a_login_file() {
        assert!(HarnessKind::Freepi.login_check().is_some());
        assert!(HarnessKind::Freebuff.login_check().is_some());
        assert!(HarnessKind::Jcode.login_check().is_some());
        // Unharnessed keeps provider credentials in its agent dir.
        let uh = HarnessKind::Unharnessed.login_check().unwrap();
        assert!(uh.path.ends_with(".unharnessed/auth.json"), "{:?}", uh.path);
        // OpenCode keeps its credentials in its config home; the check is what
        // tells `mx doctor` that a worker can only ask for a login.
        let check = HarnessKind::Opencode.login_check().unwrap();
        assert!(
            check.path.ends_with("opencode/auth.json"),
            "{:?}",
            check.path
        );
        assert!(HarnessKind::Claude.login_check().is_none());
        assert!(HarnessKind::Fx.login_check().is_none());
        assert!(HarnessKind::Pi.login_check().is_none());
        assert!(HarnessKind::Custom.login_check().is_none());
    }

    #[test]
    fn jcode_gets_a_private_daemon_socket() {
        let root = crate::util::TempRoot::new("hjcode");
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
        let plan = HarnessKind::Jcode.driver().spawn_plan(&ctx).unwrap();
        assert_eq!(plan.args[0], "--socket");
        assert!(
            plan.args[1].starts_with(
                &crate::util::project_state_dir(root.path())
                    .join("jcode")
                    .display()
                    .to_string()
            ),
            "{:?}",
            plan.args
        );
        assert!(plan.args[1].ends_with("mx-w.sock"), "{:?}", plan.args);
        // A second spawn for the same worker reuses the socket path, so a
        // restart reattaches to the daemon that inherited its environment.
        let again = HarnessKind::Jcode.driver().spawn_plan(&ctx).unwrap();
        assert_eq!(plan.args, again.args);
    }

    #[test]
    fn state_paths_are_the_omp_jcode_and_unharnessed_directories() {
        let root = crate::util::TempRoot::new("hstate");
        let state = crate::util::project_state_dir(root.path());
        let paths = state_paths(root.path(), "mx-w");
        assert_eq!(
            paths,
            vec![
                state.join("omp").join("sessions").join("mx-w"),
                state.join("jcode"),
                state.join("unharnessed").join("sessions").join("mx-w"),
            ],
            "the sandbox binds this list writable; it must not invent paths"
        );
        // The one accessor callers use for OMP returns the same path, so a
        // worker cannot be launched with one directory and sandboxed with
        // another.
        assert_eq!(omp_session_dir(root.path(), "mx-w"), paths[0]);
    }

    #[test]
    fn unharnessed_gets_a_private_session_directory_on_every_launch() {
        let root = crate::util::TempRoot::new("huh");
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
        let plan = HarnessKind::Unharnessed.driver().spawn_plan(&ctx).unwrap();
        assert_eq!(plan.args[0], "--session-dir");
        assert_eq!(
            plan.args[1],
            unharnessed_session_dir(root.path(), "mx-w")
                .display()
                .to_string()
        );
        // `--continue` is the configured resume_args, not a spawn-plan flag, so
        // the plan never carries it (a resume replaces the prompt with it).
        assert!(
            !plan.args.contains(&"--continue".to_string()),
            "{:?}",
            plan.args
        );
        // A resume sets the same private directory, so --continue reloads only
        // this worker's conversation.
        let resumed = HarnessCtx {
            resume: true,
            ..ctx
        };
        let plan = HarnessKind::Unharnessed
            .driver()
            .spawn_plan(&resumed)
            .unwrap();
        assert_eq!(
            plan.args[1],
            unharnessed_session_dir(root.path(), "mx-w")
                .display()
                .to_string()
        );
    }

    #[test]
    fn the_key_typed_harnesses_that_start_fresh_retype_on_resume() {
        // jcode and opencode have no usable resume flag, so a restart launches
        // a fresh client; without retyping, the worker would sit idle. freebuff
        // retypes because its --continue opens an empty chat. freepi is the
        // exception: it keeps its conversation across --continue.
        assert!(HarnessKind::Jcode.retypes_task_on_resume());
        assert!(HarnessKind::Opencode.retypes_task_on_resume());
        assert!(HarnessKind::Freebuff.retypes_task_on_resume());
        assert!(!HarnessKind::Freepi.retypes_task_on_resume());
    }

    #[test]
    fn every_builtin_is_fully_wired() {
        // The static half of "perfectly supported": every built-in name
        // resolves to a non-Custom driver, round-trips through as_str, has a
        // default config entry with a non-empty command, and its spawn plan is
        // well-formed on both a fresh launch and a resume (no panic, and a
        // resume of an isolating harness carries --continue).
        let cfg = crate::config::Config::default();
        for name in BUILTINS {
            let kind = HarnessKind::from_name(name);
            assert_ne!(kind, HarnessKind::Custom, "{name} is a built-in");
            assert_eq!(kind.as_str(), name, "{name} round-trips");
            let driver = kind.driver();
            let h = cfg.harness(name).unwrap_or_else(|| panic!("{name} config"));
            assert!(!h.command.trim().is_empty(), "{name} command");

            let root = crate::util::TempRoot::new("wire");
            let policy = crate::policy::ToolPolicy::all();
            let base = HarnessCtx {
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
            // Codex's spawn plan writes a trust profile under CODEX_HOME (the
            // real home here); the isolated integration suite covers it, so the
            // static check skips the plan for Codex to avoid touching $HOME.
            if matches!(kind, HarnessKind::Codex) {
                continue;
            }
            let fresh = driver.spawn_plan(&base).expect("fresh spawn plan");
            let resumed = driver
                .spawn_plan(&HarnessCtx {
                    resume: true,
                    ..base
                })
                .expect("resume spawn plan");
            // A resume that isolates a worker's conversation carries --continue
            // (OMP via the plan; the configured-resume harnesses via argv).
            if matches!(kind, HarnessKind::Omp) {
                assert!(resumed.args.contains(&"--continue".to_string()), "{name}");
                assert!(!fresh.args.contains(&"--continue".to_string()), "{name}");
            }
        }
    }

    #[test]
    fn jcode_falls_back_to_a_per_worker_directory_when_sun_path_overflows() {
        let base = crate::util::TempRoot::new("hjcode-long");
        let deep = base.join(concat!(
            "a-deep-project-root-",
            "0123456789-0123456789-0123456789-0123456789-0123456789-",
            "0123456789-0123456789-0123456789-0123456789-0123456789-",
            "0123456789-0123456789"
        ));
        std::fs::create_dir_all(&deep).unwrap();
        let policy = crate::policy::ToolPolicy::all();
        // A plain fn rather than a closure: the context borrows the policy,
        // and a closure cannot express that lifetime in its return type.
        fn ctx<'a>(
            root: &'a Path,
            policy: &'a crate::policy::ToolPolicy,
            session: &'a str,
        ) -> HarnessCtx<'a> {
            HarnessCtx {
                worker: "w",
                parent: "p",
                root,
                dir: root,
                socket: "mx",
                policy,
                session,
                resume: false,
                fresh: false,
            }
        }
        let first = HarnessKind::Jcode
            .driver()
            .spawn_plan(&ctx(deep.as_path(), &policy, "mx-w"))
            .unwrap();
        let socket = PathBuf::from(&first.args[1]);
        // A socket path must fit sun_path (108 bytes including the NUL), and
        // the fallback directory must be outside the project: the project is
        // what overflowed.
        assert!(socket.as_os_str().len() < 108, "{}", socket.display());
        assert!(
            !socket.starts_with(&deep),
            "{} stayed under the deep root",
            socket.display()
        );
        assert!(
            socket.starts_with(std::env::temp_dir())
                || socket.starts_with(crate::sandbox::runtime_dir()),
            "{} is not under a runtime directory",
            socket.display()
        );
        // Two sandboxed jcode workers must never share a directory, or they
        // would share one daemon and one identity.
        let second = HarnessKind::Jcode
            .driver()
            .spawn_plan(&ctx(deep.as_path(), &policy, "mx-other"))
            .unwrap();
        assert_ne!(first.args, second.args, "{:?}", second.args);
        assert_ne!(
            socket.parent(),
            PathBuf::from(&second.args[1]).parent(),
            "two workers share a socket directory"
        );
    }
}
