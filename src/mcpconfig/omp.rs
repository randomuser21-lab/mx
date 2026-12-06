//! OMP loads a native TypeScript extension in-process: exact tool names and no
//! JSON-RPC bridge. The extension declares the mx tools' approval policies
//! itself. This module builds the extension text (with the canonical rule
//! injected and the binary path left as a sentinel for the tracked copy) and
//! wires it into a worker launch.
use std::sync::OnceLock;

use crate::harness::HarnessCtx;
use crate::util::{atomic_write, display_safe};

use super::capabilities::capability_rule_paragraph;
use super::setup::McpSetup;

/// The declaration `omp_extension_body` rewrites. A file still carrying it was
/// written before the rule existed (or by a template copy) and must not be
/// treated as current: the fingerprint covers the template *and* the rule, so a
/// body that kept the sentinel would advertise the fallback description while
/// looking up to date.
const OMP_RULE_DECLARATION: &str = "= \"__MX_CAPABILITY_RULE__\";";

/// Escape a value for the inside of a JavaScript double-quoted string.
fn js_string_literal(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The extension text with the canonical rule injected and the binary path left
/// as its sentinel. This is what the repository commits: it carries the rule a
/// model reads while deciding, and it survives a spawn without mx rewriting the
/// tracked file with a machine-specific path.
pub(crate) fn omp_extension_rule_body() -> &'static str {
    // The 24 KB template with the canonical rule injected never changes for the
    // life of the process, so build it once and hand out a borrow: callers no
    // longer re-include and re-copy the template on every spawn.
    static BODY: OnceLock<String> = OnceLock::new();
    BODY.get_or_init(|| {
        include_str!("../../tools/mx-omp.ts").replacen(
            "__MX_CAPABILITY_RULE__",
            &js_string_literal(&capability_rule_paragraph()),
            1,
        )
    })
    .as_str()
}

/// The OMP extension text with the binary path and the canonical capability
/// rule baked in. `replacen(1)`: only the declaration gets the value; the
/// guard inside the next line must keep its sentinel, otherwise the comparison
/// always matches and the fallback never fires.
pub(crate) fn omp_extension_body(mx: &str) -> String {
    // Assemble the fingerprint, the cached rule body and the binary path into a
    // single buffer: one allocation instead of a `replacen` copy of the 24 KB
    // body plus a `format!` copy. Only the first `__MX_BIN__` is substituted,
    // matching `replacen(_, _, 1)`.
    let body = omp_extension_rule_body();
    let bin = js_string_literal(mx);
    let fp = extension_fingerprint();
    let mut out = String::with_capacity(fp.len() + 1 + body.len() + bin.len());
    out.push_str(&fp);
    out.push('\n');
    match body.find("__MX_BIN__") {
        Some(pos) => {
            out.push_str(&body[..pos]);
            out.push_str(&bin);
            out.push_str(&body[pos + "__MX_BIN__".len()..]);
        }
        None => out.push_str(body),
    }
    out
}

/// The extension text for a copy the repository tracks: the fingerprint and the
/// canonical rule, with the binary path left as its sentinel so a spawn never
/// bakes a machine-specific absolute path into a tracked file. The template
/// resolves the sentinel to `mx` on PATH.
pub(crate) fn omp_extension_tracked_body() -> String {
    format!("{}\n{}", extension_fingerprint(), omp_extension_rule_body())
}

/// Marker identifying the extension text this binary would write. A copy
/// without it comes from an older mx and is refreshed before use, so an
/// upgraded binary never keeps advertising a stale tool schema. The hash
/// covers the template and the injected capability rule — the two things that
/// change the text — and nothing else, so the marker does not depend on where
/// the binary happens to live.
pub(crate) fn extension_fingerprint() -> String {
    // The hash covers the template and the injected rule, both fixed for the
    // process, so compute it once instead of re-including the 24 KB template
    // and re-hashing it on every call.
    static FINGERPRINT: OnceLock<String> = OnceLock::new();
    FINGERPRINT
        .get_or_init(|| {
            let seeded = format!(
                "{}\u{0}{}",
                include_str!("../../tools/mx-omp.ts"),
                capability_rule_paragraph()
            );
            format!(
                "// mx-extension-schema: {:016x}",
                crate::util::fnv1a(&seeded)
            )
        })
        .clone()
}

/// True when the installed copy is the text this binary would write. A file
/// that kept `OMP_RULE_DECLARATION` is rejected even if its header matches:
/// the header alone does not prove the rule was injected, and a copy without it
/// silences the `spawn_worker` description.
fn omp_extension_is_current(text: &str) -> bool {
    text.contains(&extension_fingerprint()) && !text.contains(OMP_RULE_DECLARATION)
}

/// OMP loads a native TypeScript extension in-process: exact tool names and no
/// JSON-RPC bridge. The extension declares the mx tools' approval policies
/// itself.
///
/// Always pass -e: OMP only discovers .omp/extensions from its cwd, and a worker
/// may run in a different directory. OMP already deduplicates extension paths by
/// realpath.
pub(crate) fn omp_setup(ctx: &HarnessCtx) -> Result<McpSetup, String> {
    let mx_s = ctx.mx();
    let installed = ctx.root.join(".omp").join("extensions").join("mx-omp.ts");
    // A copy written by an older mx keeps advertising the tool schema of that
    // binary: an upgrade would leave workers without the new arguments (mx_tools)
    // forever. Refresh a stale copy in place; when the project is
    // read-only the spawn still proceeds with the private copy below, and "mx
    // install omp" is the repair.
    if installed.exists() {
        let fresh = std::fs::read_to_string(&installed)
            .map(|text| omp_extension_is_current(&text))
            .unwrap_or(false);
        // The tracked copy is refreshed with the sentinel body, never with this
        // machine's binary path: a spawn must not rewrite a file the repository
        // tracks with a machine-specific absolute path. The template falls back
        // to `mx` on PATH while the sentinel is intact.
        let usable = fresh || atomic_write(&installed, &omp_extension_tracked_body()).is_ok();
        if usable {
            return Ok(McpSetup {
                args: vec!["-e".into(), installed.display().to_string()],
                files: vec![installed],
            });
        }
    }
    let dir = crate::util::project_state_dir(ctx.root).join("omp");
    crate::util::ensure_dir(&dir).map_err(|e| {
        format!(
            "cannot create {}: {}",
            display_safe(&dir.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    let file = dir.join("mx-omp.ts");
    atomic_write(&file, &omp_extension_body(&mx_s)).map_err(|e| {
        format!(
            "cannot write {}: {}",
            display_safe(&file.display().to_string(), false),
            display_safe(&e.to_string(), false)
        )
    })?;
    Ok(McpSetup {
        args: vec!["-e".into(), file.display().to_string()],
        files: vec![file],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omp_setup_loads_native_extension_without_blocking_tools() {
        let root = crate::util::TempRoot::new("mcpo");
        std::fs::create_dir_all(&root).unwrap();
        let setup = super::super::setup::setup_in(
            &root,
            "omp",
            "",
            "",
            &root,
            "",
            &crate::policy::ToolPolicy::all(),
        )
        .unwrap();
        // The extension is loaded explicitly and no built-in tool is excluded.
        assert_eq!(setup.args.first().map(String::as_str), Some("-e"));
        assert!(!setup.args.iter().any(|a| a == "--exclude-tools"));
        assert!(!setup.args.iter().any(|a| a == "--tools"));
        let text = std::fs::read_to_string(&setup.files[0]).unwrap();
        assert!(text.contains("registerTool"));
        assert!(text.contains("spawn_worker"));
    }

    /// A copy that kept the rule sentinel advertised the fallback description
    /// while carrying a current-looking header whenever the hash covered only
    /// the template. The header alone must never be enough.
    #[test]
    fn a_sentinel_bearing_extension_is_never_current() {
        let injected = format!("{}\n{}", extension_fingerprint(), omp_extension_rule_body());
        assert!(
            !injected.contains(OMP_RULE_DECLARATION),
            "the injected body must not keep the declaration sentinel"
        );
        assert!(omp_extension_is_current(&injected));
        // Same header, rule never injected: what a template-only hash accepted.
        let sentinel = format!(
            "{}\n{}",
            extension_fingerprint(),
            include_str!("../../tools/mx-omp.ts")
        );
        assert!(
            !omp_extension_is_current(&sentinel),
            "a body that kept {OMP_RULE_DECLARATION} must be refreshed"
        );
        assert!(!omp_extension_is_current("// generated by an older mx\n"));
        // `replacen(..., 1)` fills the FIRST occurrence. If the guard ever moved
        // above the declaration the guard would be filled instead, leaving
        // `capabilityRule` as the literal sentinel and the extension dead on
        // startup — and every assertion above would still pass.
        let template = include_str!("../../tools/mx-omp.ts");
        let declaration = template
            .find(OMP_RULE_DECLARATION)
            .expect("declaration gone");
        let guard = template
            .find("=== \"__MX_CAPABILITY_RULE__\"")
            .expect("guard gone");
        assert!(
            declaration < guard,
            "the rule declaration must come first: the guard now shadows the sentinel"
        );
        // And the generated body really lost it.
        let body = omp_extension_body("mx");
        assert!(
            !body.contains(OMP_RULE_DECLARATION),
            "the generated extension still carries the rule sentinel"
        );
        assert_eq!(
            body.matches(&capability_rule_paragraph()).count(),
            1,
            "the canonical rule must appear exactly once in the generated extension"
        );
    }

    /// The committed copy is what the project's own OMP sessions load, so it
    /// has to carry the rule: a sentinel there means every model reading the
    /// `spawn_worker` description gets the fallback instead of the decision.
    #[test]
    fn the_committed_extension_carries_the_rule() {
        let tracked = include_str!("../../.omp/extensions/mx-omp.ts");
        assert!(
            !tracked.contains(OMP_RULE_DECLARATION),
            "the committed extension kept the sentinel"
        );
        assert!(
            tracked.contains(&capability_rule_paragraph()),
            "the committed extension lacks the canonical rule"
        );
    }
}
