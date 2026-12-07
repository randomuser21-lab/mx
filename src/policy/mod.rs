//! Per-worker allowlist for the mx tools.
//!
//! A policy is either unrestricted (the orchestrator and every worker created
//! before this feature) or a concrete set of tool names. Workers can only
//! narrow the policy they inherit: a child may never gain a tool its parent
//! could not use.
//!
//! Two policy values are not MCP tools: `navigate` gates the CLI verbs that
//! move the attached tmux client (`mx back`, `mx worker open`), and
//! `set_worker_status:self` is the same tool narrowed to the caller's own
//! record.
//!
//! The implementation is split across submodules: [`parse`] turns a spec into
//! a policy, [`subset`] keeps children from widening a parent, and
//! [`tool_for_command`] maps a CLI verb to the tool it performs.
mod parse;
mod subset;
mod tool_for_command;

pub(crate) use tool_for_command::tool_for_command;

use std::collections::BTreeSet;

use crate::mcpconfig::TOOL_NAMES;

/// Names accepted by `--mx-tools` in canonical order. `TOOL_NAMES` stays the
/// ten MCP tools so `tools/list` and per-harness wiring do not advertise a
/// tool the server cannot serve.
pub(crate) fn known_tools() -> Vec<&'static str> {
    TOOL_NAMES
        .iter()
        .copied()
        .chain(std::iter::once(NAVIGATE))
        .collect()
}

/// The preset the CLI calls `parent-only`: report to the parent and nothing
/// else.
pub(crate) const PARENT_ONLY: &[&str] = &["message_parent"];

/// Tool name for `mx back` / `mx worker open`. It has no MCP schema: it is a
/// policy name for a terminal-navigation verb.
pub(crate) const NAVIGATE: &str = "navigate";

/// The default form of `set_worker_status`.
const STATUS_TOOL: &str = "set_worker_status";

/// `set_worker_status:self` allows the tool only when the target is the
/// caller's own record.
pub(crate) const STATUS_SELF: &str = "set_worker_status:self";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ToolPolicy {
    /// `None` means every mx tool is allowed.
    allowed: Option<BTreeSet<String>>,
    /// The `set_worker_status:self` form: the tool is allowed, but only for
    /// the caller's own worker name.
    status_self_only: bool,
}

impl ToolPolicy {
    pub(crate) fn all() -> Self {
        ToolPolicy {
            allowed: None,
            status_self_only: false,
        }
    }

    pub(crate) fn is_unrestricted(&self) -> bool {
        self.allowed.is_none()
    }

    /// True for the `set_worker_status:self` form. The CLI gate and the MCP
    /// tool then reject a target other than the caller.
    pub(crate) fn status_self_only(&self) -> bool {
        self.status_self_only
    }

    pub(crate) fn allows(&self, tool: &str) -> bool {
        match &self.allowed {
            None => true,
            Some(names) => names.contains(tool),
        }
    }

    /// Allowed tools in the canonical declaration order. The `:self` form is
    /// serialized as its own name so a record round-trips without losing the
    /// narrower scope.
    pub(crate) fn names(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        for name in TOOL_NAMES.iter().chain(std::iter::once(&NAVIGATE)) {
            if !self.allows(name) {
                continue;
            }
            if *name == STATUS_TOOL && self.status_self_only {
                out.push(STATUS_SELF);
            } else {
                out.push(*name);
            }
        }
        out
    }

    /// Canonical value for the registry and `MX_TOOLS`.
    pub(crate) fn spec(&self) -> String {
        match &self.allowed {
            None => "all".to_string(),
            // Keep the empty allowlist distinct from the unrestricted default:
            // every env consumer reads "" as "all".
            Some(names) if names.is_empty() => "none".to_string(),
            Some(_) => self.names().join(","),
        }
    }

    /// The redirect appended to a `set_worker_status` denial.
    ///
    /// A restricted worker is told to end with `mx worker status done`, which
    /// needs exactly the capability the policy denies. Without this sentence
    /// the denial reads as a dead end and the worker retries it; the completion
    /// channel (`submit-result`) is mapped to `message_parent`, so a worker that
    /// may report to its parent may always finish. `None` when the tool is
    /// allowed, so `mx worker status done` is only named when it works.
    pub(crate) fn status_denial_hint(&self) -> Option<String> {
        if self.allows(STATUS_TOOL) {
            return None;
        }
        Some(format!(
            "to end this worker use `mx worker submit-result --ok --summary \"...\"`: \
             `mx worker status done` needs the `{STATUS_TOOL}` capability, which this policy denies"
        ))
    }

    /// One line appended to a capability denial: what the caller *may* do.
    ///
    /// A refusal that only says "not available" is a dead end the model
    /// retries. Naming the allowlist turns it into a redirect, and the
    /// completion channel is named whenever the policy keeps it: a worker that
    /// may report to its parent can always finish, whatever else it lost.
    /// `None` when the tool is allowed, so a caller that is not being denied
    /// gets no hint at all.
    pub(crate) fn denial_hint(&self, tool: &str) -> Option<String> {
        if self.allows(tool) {
            return None;
        }
        let names = self.names();
        let allowed = if names.is_empty() {
            "allowed: none (`mx worker submit-result` and `report_feedback` stay open)".to_string()
        } else if self.allows("message_parent") {
            format!(
                "allowed: {}; to report to your parent use `mx worker submit-result --ok --summary \"...\"`",
                names.join(", ")
            )
        } else {
            format!("allowed: {}", names.join(", "))
        };
        Some(match self.status_denial_hint() {
            // The status write has its own, more specific redirect; keep it
            // and append the allowlist instead of replacing it.
            Some(status) if tool == STATUS_TOOL => format!("{status}; {allowed}"),
            _ => allowed,
        })
    }

    /// Human-readable allowlist for error messages: "all", the allowed tool
    /// names, or "none" when a record allowed only tools this mx no longer
    /// defines. That last case is a real, empty allowlist - nothing is
    /// permitted - and printing "" for it read like a bug.
    pub(crate) fn describe(&self) -> String {
        match &self.allowed {
            None => "all".to_string(),
            Some(names) if names.is_empty() => "none".to_string(),
            Some(_) => self.names().join(", "),
        }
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
        assert_eq!(tool_for_command("open", None, None), Some(NAVIGATE));
        assert_eq!(tool_for_command("back", None, None), Some(NAVIGATE));
    }

    #[test]
    fn navigate_is_a_policy_name_but_not_an_mcp_tool() {
        let policy = ToolPolicy::parse("set_worker_status,navigate").unwrap();
        assert!(policy.allows(NAVIGATE));
        assert_eq!(policy.names(), vec!["set_worker_status", "navigate"]);
        assert_eq!(policy.spec(), "set_worker_status,navigate");
        assert!(!crate::mcpconfig::TOOL_NAMES.contains(&NAVIGATE));
    }

    #[test]
    fn status_self_only_round_trips_and_cannot_be_combined() {
        let policy = ToolPolicy::parse("set_worker_status:self").unwrap();
        assert!(policy.allows("set_worker_status"));
        assert!(policy.status_self_only());
        assert_eq!(policy.names(), vec![STATUS_SELF]);
        assert_eq!(policy.spec(), STATUS_SELF);
        assert!(policy.is_subset_of(&ToolPolicy::all()));
        assert_eq!(
            ToolPolicy::from_names([STATUS_SELF]),
            ToolPolicy::parse(STATUS_SELF).unwrap()
        );
        assert!(ToolPolicy::parse("set_worker_status,set_worker_status:self").is_err());
        assert!(ToolPolicy::parse("set_worker_status:self,set_worker_status").is_err());
        assert!(ToolPolicy::parse("set_worker_status:self,read_worker").is_ok());
    }

    #[test]
    fn status_denial_hint_names_the_completion_channel_only_when_denied() {
        let parent_only = ToolPolicy::parse("parent-only").unwrap();
        let hint = parent_only.status_denial_hint().unwrap();
        assert!(hint.contains("mx worker submit-result"), "{hint}");
        assert!(hint.contains("set_worker_status"), "{hint}");
        // Allowed (plain or `:self`): no redirect, `mx worker status done` is
        // not offered as a fallback the worker cannot use.
        assert!(ToolPolicy::all().status_denial_hint().is_none());
        assert!(ToolPolicy::parse("set_worker_status")
            .unwrap()
            .status_denial_hint()
            .is_none());
        assert!(ToolPolicy::parse(STATUS_SELF)
            .unwrap()
            .status_denial_hint()
            .is_none());
        // A worker with no tools at all is the `none` case: it still gets the
        // completion channel named.
        assert!(ToolPolicy::parse("none")
            .unwrap()
            .status_denial_hint()
            .is_some());
    }

    #[test]
    fn a_denial_names_what_the_policy_allows() {
        // The point of the hint: a denied tool must read as a redirect, not as
        // a dead end. The allowlist is named, and so is the completion channel
        // when the policy keeps it.
        let parent_only = ToolPolicy::parse("parent-only").unwrap();
        let hint = parent_only.denial_hint("list_workers").unwrap();
        assert!(hint.contains("allowed: message_parent"), "{hint}");
        assert!(hint.contains("mx worker submit-result"), "{hint}");
        // A policy that holds the tool is not denied one.
        assert!(parent_only.denial_hint("message_parent").is_none());
        // Without message_parent there is no completion channel to name.
        let reader = ToolPolicy::parse("read_worker").unwrap();
        let hint = reader.denial_hint("spawn_worker").unwrap();
        assert!(hint.contains("allowed: read_worker"), "{hint}");
        assert!(!hint.contains("submit-result"), "{hint}");
        // `none` is a real, empty allowlist: say so, and keep the two channels
        // that no policy can close.
        let none = ToolPolicy::parse("none").unwrap();
        let hint = none.denial_hint("list_workers").unwrap();
        assert!(hint.contains("allowed: none"), "{hint}");
        assert!(hint.contains("report_feedback"), "{hint}");
        // The status write keeps its own, more specific redirect and gains the
        // allowlist rather than losing it.
        let hint = parent_only.denial_hint("set_worker_status").unwrap();
        assert!(hint.contains("mx worker status done"), "{hint}");
        assert!(hint.contains("allowed: message_parent"), "{hint}");
        // Unrestricted callers are never denied, so they get no hint.
        assert!(ToolPolicy::all().denial_hint("spawn_worker").is_none());
    }

    #[test]
    fn status_self_only_is_narrower_than_the_plain_tool() {
        let parent = ToolPolicy::parse("set_worker_status").unwrap();
        let child = ToolPolicy::parse("set_worker_status:self").unwrap();
        assert!(child.is_subset_of(&parent));
        assert!(!parent.is_subset_of(&child));
    }
}
