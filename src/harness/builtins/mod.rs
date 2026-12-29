//! The built-in harness registry: one file per harness, one [`Builtin`] each.
//!
//! A built-in is a single [`Builtin`] value that bundles everything the rest of
//! mx needs to launch and install it: its [`HarnessSpec`] (the launch command
//! line) and its [`HarnessDriver`] (spawn plan, install, login check). Adding a
//! harness is one new file here plus one `mod` line and one entry in
//! [`BUILTINS`]; removing one is the reverse.
//!
//! Identity is the [`Builtin`] itself (a `&'static Builtin` is `Copy`): there is
//! no separate enum to keep in sync. A configured name resolves through
//! [`from_name`], which returns [`CUSTOM`] for anything that matches no built-in.

pub(crate) mod claude;
pub(crate) mod codex;
pub(crate) mod freebuff;
pub(crate) mod freepi;
pub(crate) mod omp;
pub(crate) mod opencode;
pub(crate) mod pi;
pub(crate) mod unharnessed;

use super::ctx::HarnessDriver;

/// The catch-all driver for a harness mx knows nothing about: no extra
/// arguments, tmux is the only truth about its state.
struct CustomDriver;

impl HarnessDriver for CustomDriver {}

static CUSTOM_DRIVER: CustomDriver = CustomDriver;

/// One built-in harness as the binary ships it, before any user overlay. Every
/// field is a `&'static str` (or a slice of them) so the table lives in the
/// binary's read-only data: a load copies only the fields it needs into owned
/// `String`/`Vec` values, instead of allocating the whole table afresh.
pub(crate) struct HarnessSpec {
    pub name: &'static str,
    pub label: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
    pub prompt: &'static str,
    pub brief_args: &'static [&'static str],
    pub resume_args: &'static [&'static str],
    pub model_args: &'static [&'static str],
    pub models: &'static [&'static str],
    pub models_command: &'static [&'static str],
    pub models_json_key: &'static str,
    pub models_column: usize,
    pub models_skip_lines: usize,
    /// The project file this harness reads as instructions, and the only thing
    /// `mx install` writes. A worker is controlled through the CLI alone, so
    /// nothing harness-specific is installed any more: the field is data, not a
    /// driver hook, because eight of the nine harnesses answer `AGENTS.md` and
    /// the ninth (`claude`) answers `CLAUDE.md`.
    pub instructions_file: &'static str,
}

/// One built-in integration: its launch spec, its driver and any name aliases.
/// A `&'static Builtin` is the harness identity used everywhere a name was
/// compared before.
#[derive(Clone, Copy)]
pub(crate) struct Builtin {
    pub spec: &'static HarnessSpec,
    pub aliases: &'static [&'static str],
    pub driver: &'static dyn HarnessDriver,
}

/// The built-in table, in canonical order. One entry per `mod` above.
pub(crate) static BUILTINS: &[&Builtin] = &[
    &claude::BUILTIN,
    &codex::BUILTIN,
    &freebuff::BUILTIN,
    &omp::BUILTIN,
    &pi::BUILTIN,
    &freepi::BUILTIN,
    &opencode::BUILTIN,
    &unharnessed::BUILTIN,
];

/// The catch-all identity for a configured name that matches no built-in: no
/// extra arguments, tmux is the only truth about its state.
pub(crate) static CUSTOM: Builtin = Builtin {
    spec: &HarnessSpec {
        name: "",
        label: "",
        command: "",
        args: &[],
        prompt: "",
        brief_args: &[],
        resume_args: &[],
        model_args: &[],
        models: &[],
        models_command: &[],
        models_json_key: "",
        models_column: 0,
        models_skip_lines: 0,
        instructions_file: "AGENTS.md",
    },
    aliases: &[],
    driver: &CUSTOM_DRIVER,
};

/// The built-in names, canonical order, comma-separated: the list `mx install`
/// prints when asked for an unsupported harness.
pub(crate) fn builtin_names() -> String {
    BUILTINS
        .iter()
        .map(|b| b.spec.name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The built-in a configured name wraps, or [`CUSTOM`].
///
/// Exact names first. Configured aliases such as `omp-local` or `codex_agent`
/// are named after the built-in they wrap, so they resolve to it; matching
/// happens only at a word boundary, because a substring match turned a custom
/// harness such as `company` into `omp` and gave it OMP flags. Nothing declares
/// such a name an alias, so it warns once: a custom harness that happens to be
/// called `omp-local` would otherwise inherit OMP's flags in silence.
pub(crate) fn from_name(name: &str) -> &'static Builtin {
    // Hot path: an exact built-in name. `eq_ignore_ascii_case` matches without
    // the `to_ascii_lowercase` allocation this used to do for every worker on
    // every dashboard tick, and it returns before the alias scan below.
    if let Some(builtin) = exact(name) {
        return builtin;
    }
    // Alias by naming convention (`omp_local`, `codex-fast`): rare, and it needs
    // case-folding for the boundary scan, so the allocation lives here off the
    // hot path rather than on every call.
    let lower = name.to_ascii_lowercase();
    for builtin in BUILTINS {
        for known in std::iter::once(builtin.spec.name).chain(builtin.aliases.iter().copied()) {
            let prefixed = lower
                .strip_prefix(known)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'));
            let suffixed = lower
                .strip_suffix(known)
                .is_some_and(|rest| rest.ends_with('-') || rest.ends_with('_'));
            if prefixed || suffixed {
                warn_undeclared_alias(name, builtin);
                return builtin;
            }
        }
    }
    &CUSTOM
}

/// Allocation-free, case-insensitive exact match against the built-in table and
/// its declared aliases.
pub(crate) fn exact(name: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().copied().find(|b| {
        b.spec.name.eq_ignore_ascii_case(name)
            || b.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
    })
}

impl Builtin {
    /// Whether a restart continues this harness's conversation, so the task
    /// must not be delivered twice (see the driver hook). Production code asks
    /// [`continues_task`](Self::continues_task), which folds the config half in;
    /// this is the driver's answer alone, which the harness tests pin.
    #[cfg(test)]
    pub(crate) fn continues_conversation(self) -> bool {
        self.driver.continues_conversation()
    }

    /// The per-worker conversation directory this harness owns, if any: created
    /// by its spawn plan, removed by `mx worker kill --forget`.
    pub(crate) fn session_state_dir(
        self,
        root: &std::path::Path,
        session: &str,
    ) -> Option<std::path::PathBuf> {
        self.driver.session_state_dir(root, session)
    }

    /// Remove the per-worker files this harness owns.
    pub(crate) fn purge_per_worker(
        self,
        root: &std::path::Path,
        worker: &str,
    ) -> Result<(), String> {
        self.driver.purge_per_worker(root, worker)
    }

    /// True for Codex only, alias included. Used where the Codex UI itself is
    /// the concern (doctor checks the flags that keep its pane observable),
    /// never for status decisions.
    /// Whether a restart of this harness keeps the conversation, i.e. the
    /// restarted worker does not need the task retyped. It is one rule with two
    /// sources — the driver's `continues_conversation` hook and the spec's
    /// `resume_args` — and callers must not spell the disjunction themselves:
    /// `worker/restart.rs` had it twice and `harness/tests.rs` a third time, so
    /// adding a harness that resumes one way but not the other could pass all
    /// three by luck.
    pub(crate) fn continues_task(self, resume_args: &[String]) -> bool {
        self.driver.continues_conversation() || !resume_args.is_empty()
    }

    pub(crate) fn is_codex(self) -> bool {
        self.spec.name == "codex"
    }

    /// True for OMP, alias included: the one harness whose brief channel is the
    /// project instructions block, and so the one a legacy `brief_args` had to
    /// migrate.
    pub(crate) fn is_omp(self) -> bool {
        self.spec.name == "omp"
    }

    /// True for Claude Code, which reads `CLAUDE.md` instead of `AGENTS.md`.
    /// The driver decides the file name at install time; this predicate is what
    /// `mx doctor` uses to ask about the same file without installing.
    pub(crate) fn is_claude(self) -> bool {
        self.spec.name == "claude"
    }

    /// How a worker of this harness receives its task.
    pub(crate) fn task_delivery(self) -> super::ctx::TaskDelivery {
        self.driver.task_delivery()
    }

    /// Whether the harness's pane needs tmux extended keys (see the driver).
    pub(crate) fn needs_extended_keys(self) -> bool {
        self.driver.needs_extended_keys()
    }

    /// Whether a typed task may keep its newlines.
    pub(crate) fn multiline_keys(self) -> bool {
        self.driver.multiline_keys()
    }

    /// How many Enter presses a typed task gets before mx stops trying.
    pub(crate) fn submit_presses(self) -> u8 {
        self.driver.submit_presses()
    }

    /// The login marker `mx doctor` reports, if this harness has one.
    pub(crate) fn login_check(self) -> Option<super::ctx::LoginCheck> {
        self.driver.login_check()
    }
}

/// A configured name that resolves to a built-in only by naming convention
/// (`omp-local`, `codex_fast`) is an alias nobody declared: a custom harness
/// with that name is driven like the built-in (spawn plan, task delivery) but
/// keeps its own config entry. Warn once per name per process, because
/// `from_name` runs for every worker of every list.
fn warn_undeclared_alias(name: &str, builtin: &Builtin) {
    use std::collections::HashSet;
    use std::sync::{LazyLock, Mutex};
    static SEEN: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));
    let Ok(mut seen) = SEEN.lock() else {
        return;
    };
    if !seen.insert(name.to_ascii_lowercase()) {
        return;
    }
    drop(seen);
    crate::log::warning(
        "harness",
        &format!(
            "`{}` is not a built-in name but is driven like `{}`: it gets that harness's session handling, not its command, args or brief",
            crate::util::display_safe(name, false),
            builtin.spec.name
        ),
    );
}
