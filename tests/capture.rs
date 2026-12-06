mod common;

use common::*;

/// The alternate screen is probed regardless of tmux version, and the richer of
/// the two captures wins: a full-screen harness paints `-a` while the primary
/// is blank. The old code skipped `-a` on exactly 3.8 (the fake's version), so
/// it returned the blank primary here.
#[test]
fn capture_prefers_the_alternate_screen_when_it_holds_more() {
    let p = Project::new("capture-alt");
    write_config(&p.dir);
    spawn_one(&p, "main");
    let (ok, out, err) = p.run_env(
        &["capture", "main"],
        &[
            ("MX_FAKE_PANE", ""),
            ("MX_FAKE_ALT", "alternate screen content"),
        ],
    );
    assert!(ok, "{err}");
    assert!(out.contains("alternate screen content"), "{out}");
}
