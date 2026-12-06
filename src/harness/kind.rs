//! The harness identity enum and the name-resolution rules that map a
//! configured name onto a built-in.

use super::builtin::BUILTINS;
use super::ctx::{HarnessDriver, LoginCheck, StatusSource, TaskDelivery};
use super::drivers::CUSTOM;
use std::collections::HashSet;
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

/// The built-in names, canonical order, comma-separated: the list `mx install`
/// prints when asked for an unsupported harness.
pub(super) fn builtin_names() -> String {
    BUILTINS
        .iter()
        .map(|b| b.name)
        .collect::<Vec<_>>()
        .join(", ")
}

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
        for builtin in BUILTINS {
            let known = builtin.name;
            let prefixed = lower
                .strip_prefix(known)
                .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'));
            let suffixed = lower
                .strip_suffix(known)
                .is_some_and(|rest| rest.ends_with('-') || rest.ends_with('_'));
            if prefixed || suffixed {
                warn_undeclared_alias(name, builtin.kind);
                return builtin.kind;
            }
        }
        Self::Custom
    }

    fn exact(name: &str) -> Option<Self> {
        // Allocation-free, case-insensitive exact match against the built-in
        // table and its declared aliases.
        BUILTINS
            .iter()
            .find(|b| {
                b.name.eq_ignore_ascii_case(name)
                    || b.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
            })
            .map(|b| b.kind)
    }

    /// The built-in's canonical name, or `""` for a custom harness.
    pub fn as_str(self) -> &'static str {
        BUILTINS
            .iter()
            .find(|b| b.kind == self)
            .map_or("", |b| b.name)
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
        BUILTINS
            .iter()
            .find(|b| b.kind == self)
            .map_or(&CUSTOM, |b| b.driver)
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
    drop(seen);
    crate::log::warning(
        "harness",
        &format!(
            "`{}` is not a built-in name but resolves to `{}`: a custom harness with that name inherits its flags and status source",
            crate::util::display_safe(name, false),
            kind.as_str()
        ),
    );
}