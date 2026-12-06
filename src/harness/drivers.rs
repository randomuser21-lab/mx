//! One driver struct per built-in integration, the statics the built-in table
//! points at, and the trait impls that give each harness its behaviour.

use super::ctx::{HarnessCtx, HarnessDriver, LoginCheck, SpawnPlan, StatusSource, TaskDelivery};
use super::helpers::{jcode_socket, omp_session_dir, unharnessed_session_dir};
use super::kind::HarnessKind;
use crate::mcpconfig::McpSetup;
use std::path::{Path, PathBuf};

pub(super) struct ClaudeDriver;
pub(super) struct CodexDriver;
pub(super) struct PrimeDriver;
pub(super) struct OmpDriver;
pub(super) struct PiDriver;
pub(super) struct FreepiDriver;
pub(super) struct FreebuffDriver;
pub(super) struct FxDriver;
pub(super) struct JcodeDriver;
pub(super) struct OpencodeDriver;
pub(super) struct UnharnessedDriver;
/// A harness mx knows nothing about: no MCP entry, no extra arguments, tmux is
/// the only truth about its state.
pub(super) struct CustomDriver;

pub(super) static CLAUDE: ClaudeDriver = ClaudeDriver;
pub(super) static CODEX: CodexDriver = CodexDriver;
pub(super) static PRIME: PrimeDriver = PrimeDriver;
pub(super) static OMP: OmpDriver = OmpDriver;
pub(super) static PI: PiDriver = PiDriver;
pub(super) static FREEPI: FreepiDriver = FreepiDriver;
pub(super) static FREEBUFF: FreebuffDriver = FreebuffDriver;
pub(super) static FX: FxDriver = FxDriver;
pub(super) static JCODE: JcodeDriver = JcodeDriver;
pub(super) static OPENCODE: OpencodeDriver = OpencodeDriver;
pub(super) static UNHARNESSED: UnharnessedDriver = UnharnessedDriver;
pub(super) static CUSTOM: CustomDriver = CustomDriver;

impl HarnessDriver for OmpDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::omp_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Omp)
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
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Codex)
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
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Prime)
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
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Claude)
    }
}

impl HarnessDriver for PiDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::pi_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Pi)
    }
}

impl HarnessDriver for FreebuffDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::freebuff_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Freebuff)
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
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Freepi)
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
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Fx)
    }
}

impl HarnessDriver for JcodeDriver {
    fn setup_mcp(&self, ctx: &HarnessCtx) -> Result<McpSetup, String> {
        crate::mcpconfig::jcode_setup(ctx)
    }

    fn install(&self, name: &str, root: &Path) -> Result<Vec<PathBuf>, String> {
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Jcode)
    }

    fn spawn_plan(&self, ctx: &HarnessCtx) -> Result<SpawnPlan, String> {
        // The path comes from `jcode_socket`: the socket's directory must
        // exist before jcode binds it, or the daemon never starts.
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
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Opencode)
    }

    // `task_delivery` and `retypes_task_on_resume` keep the trait defaults
    // (Argv, false): OpenCode 2.4.2's TUI takes `--prompt` (the first free
    // argument is the directory to start in), so the task rides in argv and
    // nothing is typed into the composer; and `--session ses_<name>` continues
    // this worker's own session with the task re-sent from `args` on every
    // launch, so there is nothing to re-type.
    fn submit_presses(&self) -> u8 {
        // Unused: the task is delivered in argv, so no Enter is pressed.
        0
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
        crate::mcpconfig::install_for_kind(root, name, HarnessKind::Unharnessed)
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
