//! The built-in harness registry: one file per harness, one [`Builtin`] each.
//!
//! A built-in is a single [`Builtin`] value that bundles everything the rest of
//! mx needs to launch, wire and install it: its [`HarnessSpec`] (the launch
//! command line), its [`HarnessDriver`] (spawn plan, MCP wiring, install, login
//! check) and its doctor wiring path. Adding a harness is one new file here plus
//! one `mod` line and one entry in [`BUILTINS`]; removing one is the reverse.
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

use std::path::{Path, PathBuf};

use super::ctx::HarnessDriver;

/// The catch-all driver for a harness mx knows nothing about: no MCP entry, no
/// extra arguments, tmux is the only truth about its state.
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
}

/// The wiring-location fn pointer every built-in carries: `Some` for a
/// harness with a persistent wiring file `mx install` writes (project- or
/// user-level), `None` only when the harness has no such file and is wired
/// per-worker/launch-arg instead. `None` must not hide a real persistent
/// file: doctor reports `None` as n/a, so a lying `None` makes a stale
/// global entry invisible (HA-03).
type WiringPath = fn(&Path) -> (&'static str, PathBuf);

/// One built-in integration: its launch spec, its driver, any name aliases, and
/// where its persistent wiring lives (for `mx doctor`). A `&'static Builtin` is
/// the harness identity used everywhere a name was compared before.
#[derive(Clone, Copy)]
pub(crate) struct Builtin {
    pub spec: &'static HarnessSpec,
    pub aliases: &'static [&'static str],
    pub driver: &'static dyn HarnessDriver,
    /// Where `mx install` writes the persistent wiring, as `(scope, path)`;
    /// `None` means there is no persistent wiring file (per-worker /
    /// launch-arg based only). Read-only.
    pub wiring_path: Option<WiringPath>,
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
/// MCP entry, no extra arguments, tmux is the only truth about its state.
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
    },
    aliases: &[],
    driver: &CUSTOM_DRIVER,
    wiring_path: None,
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
fn exact(name: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().copied().find(|b| {
        b.spec.name.eq_ignore_ascii_case(name)
            || b.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
    })
}

impl Builtin {
    /// The built-in's canonical name, or `""` for a custom harness.
    pub(crate) fn as_str(self) -> &'static str {
        self.spec.name
    }

    /// True for OMP only, alias included. Kept exact: OMP is the built-in whose
    /// conversations live in a directory of their own, so a resume must not
    /// resend the task and a forgotten worker must drop that directory.
    pub(crate) fn is_omp(self) -> bool {
        self.spec.name == "omp"
    }

    /// True for Codex only, alias included. Used where the Codex UI itself is
    /// the concern (doctor checks the flags that keep its pane observable),
    /// never for status decisions.
    pub(crate) fn is_codex(self) -> bool {
        self.spec.name == "codex"
    }

    /// True for `OpenCode` only, alias included. Used by [`Self::wiring_paths`],
    /// the one place doctor needs `OpenCode`'s two accepted wiring locations.
    pub(crate) fn is_opencode(self) -> bool {
        self.spec.name == "opencode"
    }

    /// How a worker of this harness receives its task.
    pub(crate) fn task_delivery(self) -> super::ctx::TaskDelivery {
        self.driver.task_delivery()
    }

    /// Whether the harness's pane needs tmux extended keys (see the driver).
    pub(crate) fn needs_extended_keys(self) -> bool {
        self.driver.needs_extended_keys()
    }

    /// Whether a restart must hand the task over again because the harness
    /// cannot be trusted to have restored its conversation.
    pub(crate) fn retypes_task_on_resume(self) -> bool {
        self.driver.retypes_task_on_resume()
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

    /// Where `mx install` writes the persistent wiring, as `(scope, path)`.
    pub(crate) fn wiring_path(self, root: &Path) -> Option<(&'static str, PathBuf)> {
        self.wiring_path.map(|path| path(root))
    }

    /// Every location doctor accepts as this harness's wiring, in display
    /// order (the `mx install` target first, shown when none exists).
    /// `OpenCode` is the one harness with two: `install` writes
    /// `<root>/opencode.json` while a spawn's per-worker setup writes
    /// `<root>/.opencode/opencode.json`, and both make the server load
    /// (HA-02). Every other harness reduces to its single [`Self::wiring_path`].
    pub(crate) fn wiring_paths(self, root: &Path) -> Option<(&'static str, Vec<PathBuf>)> {
        if self.is_opencode() {
            return Some(opencode::wiring_paths(root));
        }
        self.wiring_path(root)
            .map(|(scope, path)| (scope, vec![path]))
    }
}

/// A configured name that resolves to a built-in only by naming convention
/// (`omp-local`, `codex_fast`) is an alias nobody declared: a custom harness
/// with that name inherits the built-in's launch flags and status source. Warn
/// once per name per process, because `from_name` runs for every worker of every
/// list.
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
            "`{}` is not a built-in name but resolves to `{}`: a custom harness with that name inherits its flags and status source",
            crate::util::display_safe(name, false),
            builtin.spec.name
        ),
    );
}
