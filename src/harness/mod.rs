//! The harness layer: one identity type plus one file per built-in.
//!
//! A built-in is a single [`Builtin`] value (in `builtins/<name>.rs`) that
//! bundles everything mx needs to launch and install it: its [`HarnessSpec`]
//! (the launch command line) and its [`HarnessDriver`] (spawn plan, install,
//! login check). Adding a harness is one new file plus one `mod` line and one
//! entry in [`BUILTINS`]; removing one is the reverse. There is no separate enum
//! to keep in sync: a `&'static Builtin` is the identity.
//!
//! - [`builtins`] — the per-harness files and the [`BUILTINS`] registry.
//! - [`ctx`] — the spawn context, the plan, the capability enums and the
//!   [`HarnessDriver`] trait.

pub(crate) mod builtins;
mod ctx;
#[cfg(test)]
mod tests;

pub(crate) use builtins::{builtin_names, from_name, Builtin, BUILTINS};
pub(crate) use ctx::{HarnessCtx, TaskDelivery};

/// `mx install`: write the project instructions block into the one file the
/// harness reads.
///
/// A worker is controlled through the CLI alone, so there is nothing
/// harness-specific to install: eight of the nine built-ins read `AGENTS.md`
/// and Claude Code reads `CLAUDE.md`, which is a field on the spec rather than
/// a hook. A name mx does not ship is still refused, because a silent success
/// would leave a project believing it was wired.
pub(crate) fn install(
    root: &std::path::Path,
    harness: Option<&str>,
) -> Result<(String, std::path::PathBuf), String> {
    let spec = match harness {
        None => {
            // No harness named: the file every harness but Claude Code reads.
            return crate::config::instructions::write_instructions(root, "AGENTS.md")
                .map(|path| ("AGENTS.md".to_string(), path));
        }
        Some(name) => {
            let builtin = from_name(name);
            if std::ptr::eq(builtin, &builtins::CUSTOM) {
                return Err(format!(
                    "`mx install {}` is not supported yet ({} only)",
                    crate::util::display_safe(&name.to_ascii_lowercase(), false),
                    builtin_names()
                ));
            }
            builtin.spec
        }
    };
    crate::config::instructions::write_instructions(root, spec.instructions_file)
        .map(|path| (spec.instructions_file.to_string(), path))
}
