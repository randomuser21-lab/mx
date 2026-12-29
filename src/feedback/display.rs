//! The human-readable rendering of one report.

use super::Entry;
use crate::util::display_safe;
use std::fmt::Write as _;

impl Entry {
    /// Human-readable block. `display_safe(..., true)` keeps the line breaks of
    /// the report but strips the escape sequences an agent may have pasted.
    pub(crate) fn display(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}  worker={}  parent={}  project={}  session={}  harness={}",
            crate::log::iso8601(self.ts),
            display_safe(&self.worker, false),
            display_safe(&self.parent, false),
            display_safe(&self.root, false),
            display_safe(&self.session, false),
            display_safe(&self.harness, false),
        );
        out.push_str("  feedback: ");
        out.push_str(&indent(&display_safe(&self.feedback, true)));
        out.push('\n');
        if !self.context.is_empty() {
            out.push_str("  context:  ");
            out.push_str(&indent(&display_safe(&self.context, true)));
            out.push('\n');
        }
        out
    }
}

fn indent(text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push_str("\n           ");
        }
        out.push_str(line);
    }
    out
}
