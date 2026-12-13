//! The orchestrator supervision playbook, shipped inside the mx binary.
//!
//! `OpenCode` also advertises the same text as a project skill, but a skill ID is
//! meaningless to Claude, Codex, Prime, Pi, OMP, free-pi or Freebuff. The
//! canonical copy lives in the tracked skill file and is baked into every build
//! with `include_str!`, so `mx orchestrator-skill` works in any harness, in any
//! project, with no per-harness wiring and no file beside the binary to lose.

const SKILL_MD: &str = include_str!("../.opencode/skills/orchestrator-supervision/SKILL.md");
const CHECKLIST_MD: &str = include_str!(
    "../.opencode/skills/orchestrator-supervision/references/supervision-checklist.md"
);

/// The skill body without its YAML frontmatter: the frontmatter is discovery
/// metadata for `OpenCode`, not instructions for a model reading shell output.
pub(crate) fn playbook() -> &'static str {
    let body = SKILL_MD
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(SKILL_MD, |(_, body)| body);
    body.trim_start_matches('\n')
}

/// The deeper checklist, read on demand instead of being pushed into every
/// brief and project file.
pub(crate) fn checklist() -> &'static str {
    CHECKLIST_MD
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playbook_is_the_skill_body_without_frontmatter() {
        let text = playbook();
        assert!(!text.starts_with("---"), "frontmatter leaked into stdout");
        assert!(text.starts_with("# "), "the playbook needs a title");
        assert!(
            text.contains("mx orchestrator-skill"),
            "the CLI must be named"
        );
        assert!(text.contains("mx worker wait"));
        assert!(text.contains("references/supervision-checklist.md"));
    }

    #[test]
    fn checklist_is_available_on_demand() {
        assert!(checklist().contains("# Orchestrator supervision checklist"));
        assert!(checklist().contains("Anti-patterns"));
    }
}
