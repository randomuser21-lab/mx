//! The built-in table: the single source of truth a new built-in is added to.

use super::ctx::HarnessDriver;
use super::drivers::{
    CLAUDE, CODEX, FREEBUFF, FREEPI, FX, JCODE, OMP, OPENCODE, PI, PRIME, UNHARNESSED,
};
use super::kind::HarnessKind;

/// One built-in: its canonical name, identity, driver and any accepted aliases.
/// The single source of truth the rest of the module derives from, so a new
/// built-in is one row here (plus its driver impl) and nothing else.
pub(super) struct Builtin {
    pub(super) name: &'static str,
    pub(super) kind: HarnessKind,
    pub(super) driver: &'static dyn HarnessDriver,
    /// Alternative spellings `exact` accepts beyond the canonical name.
    pub(super) aliases: &'static [&'static str],
}

pub(super) const BUILTINS: &[Builtin] = &[
    Builtin {
        name: "claude",
        kind: HarnessKind::Claude,
        driver: &CLAUDE,
        aliases: &[],
    },
    Builtin {
        name: "codex",
        kind: HarnessKind::Codex,
        driver: &CODEX,
        aliases: &[],
    },
    Builtin {
        name: "prime",
        kind: HarnessKind::Prime,
        driver: &PRIME,
        aliases: &[],
    },
    Builtin {
        name: "omp",
        kind: HarnessKind::Omp,
        driver: &OMP,
        aliases: &[],
    },
    Builtin {
        name: "pi",
        kind: HarnessKind::Pi,
        driver: &PI,
        aliases: &[],
    },
    // free-pi is a Pi fork, but it parses its own argv before Pi ever sees it,
    // so it is not Pi and must not inherit Pi's launch flags.
    Builtin {
        name: "freepi",
        kind: HarnessKind::Freepi,
        driver: &FREEPI,
        aliases: &["free-pi", "free_pi"],
    },
    Builtin {
        name: "freebuff",
        kind: HarnessKind::Freebuff,
        driver: &FREEBUFF,
        aliases: &[],
    },
    Builtin {
        name: "fx",
        kind: HarnessKind::Fx,
        driver: &FX,
        aliases: &[],
    },
    Builtin {
        name: "jcode",
        kind: HarnessKind::Jcode,
        driver: &JCODE,
        aliases: &["j-code", "j_code"],
    },
    Builtin {
        name: "opencode",
        kind: HarnessKind::Opencode,
        driver: &OPENCODE,
        aliases: &["open-code", "open_code"],
    },
    Builtin {
        name: "unharnessed",
        kind: HarnessKind::Unharnessed,
        driver: &UNHARNESSED,
        aliases: &["un-harnessed", "un_harnessed"],
    },
];
