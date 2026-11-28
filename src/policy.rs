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
use std::collections::BTreeSet;

use crate::mcpconfig::TOOL_NAMES;
use crate::util::display_safe;

/// The preset the CLI calls `parent-only`: report to the parent and nothing
/// else.
pub const PARENT_ONLY: &[&str] = &["message_parent"];

/// Tool name for `mx back` / `mx worker open`. It has no MCP schema: it is a
/// policy name for a terminal-navigation verb.
pub const NAVIGATE: &str = "navigate";

/// The default form of `set_worker_status`.
const STATUS_TOOL: &str = "set_worker_status";

/// `set_worker_status:self` allows the tool only when the target is the
/// caller's own record.
pub const STATUS_SELF: &str = "set_worker_status:self";

/// Names accepted by `--mx-tools` in canonical order. `TOOL_NAMES` stays the
/// ten MCP tools so `tools/list` and per-harness wiring do not advertise a
/// tool the server cannot serve.
pub fn known_tools() -> Vec<&'static str> {
    TOOL_NAMES
        .iter()
        .copied()
        .chain(std::iter::once(NAVIGATE))
        .collect()
}

fn is_known_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name) || name == NAVIGATE
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolPolicy {
    /// `None` means every mx tool is allowed.
    allowed: Option<BTreeSet<String>>,
    /// The `set_worker_status:self` form: the tool is allowed, but only for
    /// the caller's own worker name.
    status_self_only: bool,
}

impl ToolPolicy {
    pub fn all() -> Self {
        ToolPolicy {
            allowed: None,
            status_self_only: false,
        }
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

    pub fn is_unrestricted(&self) -> bool {
        self.allowed.is_none()
    }

    /// True for the `set_worker_status:self` form. The CLI gate and the MCP
    /// tool then reject a target other than the caller.
    pub fn status_self_only(&self) -> bool {
        self.status_self_only
    }

    pub fn allows(&self, tool: &str) -> bool {
        match &self.allowed {
            None => true,
            Some(names) => names.contains(tool),
        }
    }

    /// Allowed tools in the canonical declaration order. The `:self` form is
    /// serialized as its own name so a record round-trips without losing the
    /// narrower scope.
    pub fn names(&self) -> Vec<&'static str> {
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
    pub fn spec(&self) -> String {
        match &self.allowed {
            None => "all".to_string(),
            // Keep the empty allowlist distinct from the unrestricted default:
            // every env consumer reads "" as "all".
            Some(names) if names.is_empty() => "none".to_string(),
            Some(_) => self.names().join(","),
        }
    }

    /// `True` when every tool this policy allows is also allowed by `parent`.
    pub fn is_subset_of(&self, parent: &ToolPolicy) -> bool {
        match &self.allowed {
            None => parent.is_unrestricted(),
            Some(names) => {
                // `:self` is narrower than the plain tool, never wider.
                if self.status_self_only && !parent.status_self_only && !parent.is_unrestricted() {
                    // The parent must at least allow the plain tool.
                    return names.iter().all(|name| parent.allows(name));
                }
                // A plain `set_worker_status` is wider than the parent's
                // `:self` form, even though both name the same tool.
                if !self.status_self_only && parent.status_self_only && names.contains(STATUS_TOOL)
                {
                    return false;
                }
                names.iter().all(|name| parent.allows(name))
            }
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
    pub fn status_denial_hint(&self) -> Option<String> {
        if self.allows(STATUS_TOOL) {
            return None;
        }
        Some(format!(
            "to end this worker use `mx worker submit-result --ok --summary \"...\"`: \
             `mx worker status done` needs the `{}` capability, which this policy denies",
            STATUS_TOOL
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
    pub fn denial_hint(&self, tool: &str) -> Option<String> {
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
    pub fn describe(&self) -> String {
        match &self.allowed {
            None => "all".to_string(),
            Some(names) if names.is_empty() => "none".to_string(),
            Some(_) => self.names().join(", "),
        }
    }
}

/// Map an `mx worker` invocation (or a top-level navigation verb) to the mx
/// tool it performs. `None` means the command is not part of the gated tool
/// surface and a restricted worker may not run it.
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
        // the same capability as `capture`; the outbound message log is a
        // third way to read one.
        "inbox" | "messages" => Some("read_worker"),
        "status" => Some("set_worker_status"),
        // A worker's own result report is a message to its parent, and the
        // parent reads it back with `read_worker`. Mapping it to
        // message_parent is what lets a `parent-only` worker finish: it holds
        // exactly message_parent, and without this arm it could only ever
        // settle on the idle timeout.
        "submit-result" | "submit_result" | "submit" => Some("message_parent"),
        "wait" => Some("wait_workers"),
        "spawn" | "new" | "start" => Some("spawn_worker"),
        "spawn-team" | "spawn_team" | "team" => Some("spawn_team"),
        // `mx back` and `mx worker open` move the attached tmux client. A
        // worker allowed to run them can take over the orchestrator's
        // terminal, so they are one navigation capability.
        "back" | "home" | "open" | "attach" | "go" => Some(NAVIGATE),
        // One message to every live worker of a scope, so it is gated as
        // the tool it serves.
        "broadcast" => Some("message_objective"),
        "send" | "message" => match (target, parent) {
            (Some(target), Some(parent)) if target == parent => Some("message_parent"),
            _ => Some("message_worker"),
        },
        // `restore` recreates dead harnesses and `sandbox test` starts probe
        // workers: both are spawns under another name.
        "restore" | "sandbox-test" => Some("spawn_worker"),
        // restart and kill have no MCP tool (the MCP surface deliberately has
        // neither a restart nor a fresh flag), so there is nothing to gate
        // them as: a restricted worker must not stop or relaunch its parent's
        // sessions. They fall through to `None` like the unmapped verbs.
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
