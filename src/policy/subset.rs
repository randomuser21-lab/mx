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
}
