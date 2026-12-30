//! The harness layer: one identity type plus one file per built-in.
//!
//! A built-in is a single [`Builtin`] value (in `builtins/<name>.rs`) that
//! bundles everything mx needs to launch and install it: its `HarnessSpec`
//! (the launch command line) and its [`HarnessDriver`](ctx::HarnessDriver)
//! (spawn plan, install, login check). Adding a harness is one new file plus one `mod` line and one
//! entry in [`BUILTINS`]; removing one is the reverse. There is no separate enum
//! to keep in sync: a `&'static Builtin` is the identity.
//!
//! - [`builtins`] — the per-harness files and the [`BUILTINS`] registry.
//! - [`ctx`] — the spawn context, the plan, the capability enums and the
//!   [`HarnessDriver`](ctx::HarnessDriver) trait.

pub(crate) mod builtins;
mod ctx;
#[cfg(test)]
mod tests;

pub(crate) use builtins::{builtin_names, exact, from_name, wrapped, Builtin, BUILTINS};
pub(crate) use ctx::{HarnessCtx, Saved, TaskDelivery};

/// The instructions file `mx install <harness>` writes for one harness name.
///
/// A worker is controlled through the CLI alone, so there is nothing
/// harness-specific to install: eight of the nine built-ins read `AGENTS.md`
/// and Claude Code reads `CLAUDE.md`, which is a field on the spec rather than
/// a hook. A name mx does not ship is still refused, because a silent success
/// would leave a project believing it was wired. The caller does the write
/// (`config::instructions`), so the harness layer stays below config.
pub(crate) fn instructions_file(harness: Option<&str>) -> Result<&'static str, String> {
    match harness {
        None => Ok("AGENTS.md"),
        Some(name) => {
            let builtin = from_name(name);
            if std::ptr::eq(builtin, &raw const builtins::CUSTOM) {
                return Err(format!(
                    "`mx install {}` is not supported yet ({} only)",
                    crate::util::display_safe(&name.to_ascii_lowercase(), false),
                    builtin_names()
                ));
            }
            Ok(builtin.spec.instructions_file)
        }
    }
}
