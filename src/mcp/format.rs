//! Worker lookup and the shared report headers used by the read tools.
use crate::registry;
use std::path::Path;

pub(super) fn find(root: &Path, name: &str) -> Result<registry::Worker, String> {
    registry::find(root, name)?.ok_or_else(|| {
        format!(
            "unknown worker `{}`; run list_workers to see the available workers",
            crate::util::display_safe(name, false)
        )
    })
}

/// Format the shared `Worker/Harness/Status/Task` header used by both the
/// `read_worker` channel report and the `capture` report. Record fields are
/// untrusted display data, so each is passed through `display_safe`; `task` is
/// free text from a record and could otherwise carry terminal escapes into a
/// client.
pub(super) fn worker_header(name: &str, harness: &str, status: &str, task: &str) -> String {
    use crate::util::display_safe;
    format!(
        "Worker: {}\nHarness: {}\nStatus: {}\nTask: {}",
        display_safe(name, false),
        display_safe(harness, false),
        display_safe(status, false),
        display_safe(task, false)
    )
}

/// Format a worker report with record fields treated as untrusted display
/// data. The captured pane is sanitized by the caller.
pub(super) fn worker_text(
    name: &str,
    harness: &str,
    status: &str,
    task: &str,
    output: &str,
) -> String {
    format!(
        "{}\n\n{}",
        worker_header(name, harness, status, task),
        output
    )
}
