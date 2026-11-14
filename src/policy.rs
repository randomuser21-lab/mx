//! Per-worker allowlist for the mx tools.
//!
//! A policy is either unrestricted (the orchestrator and every worker created
//! before this feature) or a concrete set of tool names. Workers can only
//! narrow the policy they inherit: a child may never gain a tool its parent
//! could not use.
use std::collections::BTreeSet;

use crate::mcpconfig::TOOL_NAMES;

/// The preset the CLI calls `parent-only`: report to the parent and nothing
/// else.
pub const PARENT_ONLY: &[&str] = &["message_parent"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolPolicy {
    /// `None` means every mx tool is allowed.
    allowed: Option<BTreeSet<String>>,
}

impl ToolPolicy {
    pub fn all() -> Self {
        ToolPolicy { allowed: None }
    }

    /// Parse the value of `--mx-tools`: `all`, `parent-only`, `none`, or a
    /// comma-separated list. A blank value is rejected so an accidental empty
    /// flag can never mean "no tools"; `none` is the explicit empty allowlist.
    pub fn parse(spec: &str) -> Result<ToolPolicy, String> {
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
        for raw in spec.split(',') {
            let name = raw.trim();
            if name.is_empty() {
                return Err(format!("empty tool name in `{}`", spec));
            }
            if !TOOL_NAMES.contains(&name) {
                return Err(format!(
                    "unknown mx tool `{}` (known: {})",
                    name,
                    TOOL_NAMES.join(", ")
                ));
            }
            names.insert(name.to_string());
        }
        if names.is_empty() {
            return Err("a tool policy must allow at least one tool".to_string());
        }
        Ok(ToolPolicy {
            allowed: Some(names),
        })
    }

    /// Parse the environment/registry form. `all` and the empty string both
    /// mean unrestricted, matching the historical behaviour for records that
    /// predate the field. `none` is the explicit empty allowlist, so a policy
    /// that names only retired tools round-trips as "no tools" instead of
    /// collapsing into the unrestricted default.
    pub fn parse_optional(spec: &str) -> Result<ToolPolicy, String> {
        if spec.trim().is_empty() || spec.trim() == "all" {
            return Ok(ToolPolicy::all());
        }
        ToolPolicy::parse(spec)
    }

    pub fn from_names<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        // Records are hand-editable and can carry a tool from an older mx.
        // Keeping an unknown name made `allows()` true for a tool that no
        // longer exists, so filter against the declared set here.
        ToolPolicy {
            allowed: Some(
                names
                    .into_iter()
                    .map(Into::into)
                    .filter(|name: &String| TOOL_NAMES.contains(&name.as_str()))
                    .collect(),
            ),
        }
    }

    pub fn is_unrestricted(&self) -> bool {
        self.allowed.is_none()
    }

    pub fn allows(&self, tool: &str) -> bool {
        match &self.allowed {
            None => true,
            Some(names) => names.contains(tool),
        }
    }

    /// Allowed tools in the canonical declaration order.
    pub fn names(&self) -> Vec<&'static str> {
        TOOL_NAMES
            .iter()
            .copied()
            .filter(|name| self.allows(name))
            .collect()
    }

    /// Canonical value for the registry and `MX_TOOLS`.
    pub fn spec(&self) -> String {
        match &self.allowed {
            None => "all".to_string(),
            // Keep the empty allowlist distinct from the unrestricted default:
            // every env consumer reads "" as "all".
            Some(names) if names.is_empty() => "none".to_string(),
            Some(names) => names.iter().cloned().collect::<Vec<_>>().join(","),
        }
    }

    /// `True` when every tool this policy allows is also allowed by `parent`.
    pub fn is_subset_of(&self, parent: &ToolPolicy) -> bool {
        self.names().iter().all(|name| parent.allows(name))
    }

    /// Human-readable allowlist for error messages: "all", the allowed tool
    /// names, or "none" when a record allowed only tools this mx no longer
    /// defines. That last case is a real, empty allowlist - nothing is
    /// permitted - and printing "" for it read like a bug.
    pub fn describe(&self) -> String {
        match &self.allowed {
            None => "all".to_string(),
            Some(names) if names.is_empty() => "none".to_string(),
            Some(names) => names.iter().cloned().collect::<Vec<_>>().join(", "),
        }
    }

}

/// Map an `mx worker` invocation to the mx tool it performs. `None` means the
/// command is terminal navigation and stays available.
pub fn tool_for_command<'a>(
    subcommand: &str,
    target: Option<&'a str>,
    parent: Option<&'a str>,
) -> Option<&'static str> {
    match subcommand {
        "list" | "ls" => Some("list_workers"),
        // The native extensions read only their own children; this verb is
        // gated as the tool it serves, not as list_workers.
        "children" => Some("message_children"),
        "capture" | "tail" | "read" => Some("read_worker"),
        // The inbox is a second way to read a worker's report, so it needs
        // the same capability as `capture`.
        "inbox" => Some("read_worker"),
        "status" => Some("set_worker_status"),
        "wait" => Some("wait_workers"),
        "spawn" | "new" | "start" => Some("spawn_worker"),
        "send" | "message" => match (target, parent) {
            (Some(target), Some(parent)) if target == parent => Some("message_parent"),
            _ => Some("message_worker"),
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_only_is_exactly_message_parent() {
        let policy = ToolPolicy::parse("parent-only").unwrap();
        assert_eq!(policy.names(), vec!["message_parent"]);
        assert!(policy.allows("message_parent"));
        assert!(!policy.allows("list_workers"));
    }

    #[test]
    fn all_and_blank_are_unrestricted() {
        assert!(ToolPolicy::parse("all").unwrap().is_unrestricted());
        assert!(ToolPolicy::parse_optional("").unwrap().is_unrestricted());
        assert!(ToolPolicy::parse_optional("all").unwrap().is_unrestricted());
        // `none` is an explicit empty allowlist, not the unrestricted default.
        let none = ToolPolicy::parse("none").unwrap();
        assert!(!none.is_unrestricted());
        assert!(none.names().is_empty());
        assert_eq!(none.spec(), "none");
        assert_eq!(ToolPolicy::parse_optional("none").unwrap(), none);
    }

    #[test]
    fn unknown_and_empty_names_are_rejected() {
        assert!(ToolPolicy::parse("bogus").unwrap_err().contains("unknown"));
        assert!(ToolPolicy::parse("").is_err());
        assert!(ToolPolicy::parse("message_parent,").is_err());
    }

    #[test]
    fn describe_names_an_empty_allowlist() {
        assert_eq!(ToolPolicy::all().describe(), "all");
        assert_eq!(
            ToolPolicy::parse("parent-only").unwrap().describe(),
            "message_parent"
        );
        // A record from an older mx can allow only retired tools: the
        // allowlist is genuinely empty, and both the message and the serialized
        // form must say so.
        assert_eq!(ToolPolicy::from_names(["old_tool"]).describe(), "none");
        assert_eq!(ToolPolicy::from_names(["old_tool"]).spec(), "none");
        assert_eq!(
            ToolPolicy::parse_optional(&ToolPolicy::from_names(["old_tool"]).spec()).unwrap(),
            ToolPolicy::from_names(Vec::<String>::new())
        );
    }

    #[test]
    fn children_cannot_widen_the_parent_policy() {
        let parent = ToolPolicy::parse("parent-only").unwrap();
        let child = ToolPolicy::parse("message_parent,list_workers").unwrap();
        assert!(!child.is_subset_of(&parent));
        let narrower = ToolPolicy::parse("message_parent").unwrap();
        assert!(narrower.is_subset_of(&parent));
    }

    #[test]
    fn unrestricted_parent_does_not_widen_a_restricted_child() {
        let parent = ToolPolicy::all();
        let child = ToolPolicy::parse("read_worker").unwrap();
        assert!(child.is_subset_of(&parent));
    }

    #[test]
    fn command_mapping_knows_the_parent_direction() {
        assert_eq!(
            tool_for_command("children", None, None),
            Some("message_children")
        );
        assert_eq!(
            tool_for_command("send", Some("lead"), Some("lead")),
            Some("message_parent")
        );
        assert_eq!(
            tool_for_command("send", Some("peer"), Some("lead")),
            Some("message_worker")
        );
        assert_eq!(tool_for_command("open", None, None), None);
    }
}
