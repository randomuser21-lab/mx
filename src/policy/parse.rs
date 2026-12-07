//! Parsing a policy from `--mx-tools`, the environment or a registry record.
use std::collections::BTreeSet;

use crate::mcpconfig::TOOL_NAMES;
use crate::util::display_safe;

use super::{known_tools, ToolPolicy, NAVIGATE, PARENT_ONLY, STATUS_SELF, STATUS_TOOL};

pub(super) fn is_known_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name) || name == NAVIGATE
}

impl ToolPolicy {
    /// Parse the value of `--mx-tools`: `all`, `parent-only`, `none`, or a
    /// comma-separated list. A blank value is rejected so an accidental empty
    /// flag can never mean "no tools"; `none` is the explicit empty allowlist.
    pub(crate) fn parse(spec: &str) -> Result<ToolPolicy, String> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Err("a tool policy cannot be empty; use `all`, `parent-only`, `none` or a comma-separated list".to_string());
        }
        match spec {
            "all" => return Ok(ToolPolicy::all()),
            "parent-only" => return Ok(ToolPolicy::from_names(PARENT_ONLY.iter().copied())),
            // An explicit empty allowlist. Records can also reach this state
            // when every name they carried has been retired from TOOL_NAMES.
            "none" => return Ok(ToolPolicy::from_names(Vec::<String>::new())),
            _ => {}
        }
        let mut names = BTreeSet::new();
        let mut status_self_only = false;
        let mut plain_status = false;
        for raw in spec.split(',') {
            let name = raw.trim();
            if name.is_empty() {
                return Err(format!(
                    "empty tool name in `{}`",
                    display_safe(spec, false)
                ));
            }
            if name == STATUS_SELF {
                if plain_status {
                    return Err(
                        "`set_worker_status` and `set_worker_status:self` cannot be combined; the :self form is already narrower"
                            .to_string(),
                    );
                }
                names.insert(STATUS_TOOL.to_string());
                status_self_only = true;
                continue;
            }
            if name == STATUS_TOOL {
                if status_self_only {
                    return Err(
                        "`set_worker_status` and `set_worker_status:self` cannot be combined; the :self form is already narrower"
                            .to_string(),
                    );
                }
                plain_status = true;
                names.insert(name.to_string());
                continue;
            }
            if !is_known_tool(name) {
                return Err(format!(
                    "unknown mx tool `{}` (known: {})",
                    display_safe(name, false),
                    known_tools().join(", ")
                ));
            }
            names.insert(name.to_string());
        }
        if names.is_empty() {
            return Err("a tool policy must allow at least one tool".to_string());
        }
        Ok(ToolPolicy {
            allowed: Some(names),
            status_self_only,
        })
    }

    /// Parse the environment/registry form. `all` and the empty string both
    /// mean unrestricted, matching the historical behaviour for records that
    /// predate the field. `none` is the explicit empty allowlist, so a policy
    /// that names only retired tools round-trips as "no tools" instead of
    /// collapsing into the unrestricted default.
    #[cfg(test)]
    pub(crate) fn parse_optional(spec: &str) -> Result<ToolPolicy, String> {
        if spec.trim().is_empty() || spec.trim() == "all" {
            return Ok(ToolPolicy::all());
        }
        ToolPolicy::parse(spec)
    }

    pub(crate) fn from_names<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        // Records are hand-editable and can carry a tool from an older mx.
        // Keeping an unknown name made `allows()` true for a tool that no
        // longer exists, so filter against the declared set here.
        let mut allowed = BTreeSet::new();
        let mut status_self_only = false;
        for raw in names {
            let name = raw.into();
            if name == STATUS_SELF {
                allowed.insert(STATUS_TOOL.to_string());
                status_self_only = true;
            } else if is_known_tool(&name) {
                allowed.insert(name);
            }
        }
        ToolPolicy {
            allowed: Some(allowed),
            status_self_only,
        }
    }
}
