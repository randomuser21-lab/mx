//! The subset relation that keeps a child from widening its parent's policy.
use super::{ToolPolicy, STATUS_TOOL};

impl ToolPolicy {
    /// `True` when every tool this policy allows is also allowed by `parent`.
    pub(crate) fn is_subset_of(&self, parent: &ToolPolicy) -> bool {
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

    /// The policy that allows only what both allow. A team member's own
    /// `mx_tools` narrows the team's policy through this, so a team that
    /// restricted its members cannot be escaped by a member declaring a wider
    /// policy for itself (coherence F3).
    pub(crate) fn intersect(&self, other: &ToolPolicy) -> ToolPolicy {
        let allowed = match (&self.allowed, &other.allowed) {
            (None, None) => None,
            (None, Some(names)) | (Some(names), None) => Some(names.clone()),
            (Some(mine), Some(theirs)) => Some(mine.intersection(theirs).cloned().collect()),
        };
        // The narrower `:self` form wins: the intersection allows the status
        // tool only in the form neither side widened.
        let status_self_only = allowed.as_ref().is_some_and(|names| {
            names.contains(STATUS_TOOL) && (self.status_self_only || other.status_self_only)
        });
        ToolPolicy {
            allowed,
            status_self_only,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ToolPolicy;

    fn policy(spec: &str) -> ToolPolicy {
        ToolPolicy::parse(spec).unwrap()
    }

    #[test]
    fn an_intersection_keeps_only_what_both_allow() {
        // A member asking for everything under a restricted team gets the
        // team's policy, never more.
        assert_eq!(
            policy("all").intersect(&policy("parent-only")),
            policy("parent-only")
        );
        // Two restricted policies meet in the middle.
        let both = policy("message_parent,list_workers").intersect(&policy("list_workers"));
        assert_eq!(both.spec(), "list_workers");
        // Nothing in common is an explicit empty allowlist, not "all".
        assert_eq!(policy("message_parent").intersect(&policy("list_workers")).spec(), "none");
        // Unrestricted is the identity.
        assert_eq!(
            policy("all").intersect(&policy("message_parent")),
            policy("message_parent")
        );
    }

    #[test]
    fn an_intersection_keeps_the_narrower_status_form() {
        assert!(
            policy("set_worker_status")
                .intersect(&policy("set_worker_status:self"))
                .status_self_only()
        );
        assert!(
            !policy("set_worker_status:self")
                .intersect(&policy("message_parent"))
                .status_self_only()
        );
    }
}
