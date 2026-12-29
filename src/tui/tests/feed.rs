//! Unread-feed badge tests: the per-worker figure, its cap, and how it clears.

use super::*;

#[test]
fn badge_appears_after_the_channels_grow() {
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    // First pass: the dashboard has shown nothing, so the four lines the
    // channels already hold are unread.
    absorb_feed(&mut app, &[feed_of("alpha", 4)]);
    assert_eq!(unread_for(&app, "alpha"), 4);
    let plain = strip_escapes(&frame_text(&app, 80, 24, false));
    assert!(plain.contains("•4"), "badge missing: {plain:?}");

    // Two more lines arrive on the next pass.
    absorb_feed(&mut app, &[feed_of("alpha", 6)]);
    assert_eq!(unread_for(&app, "alpha"), 6);
    let plain = strip_escapes(&frame_text(&app, 80, 24, false));
    assert!(plain.contains("•6"), "badge missing: {plain:?}");
}

#[test]
fn a_huge_badge_is_capped_on_the_row() {
    // The count itself stays exact; only the rendered token is capped, so
    // a worker with a long history cannot crowd the name off its row.
    // Driven from the two numbers the badge is made of: 10000 lines seen
    // by the feed and nothing marked as viewed. The assertion is on the
    // composed row, so the cap cannot drift away from what is drawn.
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    assert!(app.seen.is_empty(), "nothing has been viewed yet");
    absorb_feed(&mut app, &[feed_of("alpha", 10_000)]);
    assert_eq!(unread_for(&app, "alpha"), 10_000);
    let plain = strip_escapes(&frame_text(&app, 80, 24, false));
    assert!(plain.contains("•9999+"), "cap missing: {plain:?}");
    assert!(!plain.contains("•10000"), "raw count leaked: {plain:?}");
    // Exactly at the cap the exact figure still shows, and the plus
    // arrives with the next line.
    absorb_feed(&mut app, &[feed_of("alpha", 9_999)]);
    let plain = strip_escapes(&frame_text(&app, 80, 24, false));
    assert!(plain.contains("•9999"), "cap missing: {plain:?}");
    assert!(!plain.contains("•9999+"), "cap applied early: {plain:?}");
    absorb_feed(&mut app, &[feed_of("alpha", 9_998)]);
    let plain = strip_escapes(&frame_text(&app, 80, 24, false));
    assert!(plain.contains("•9998"), "one short of 9999: {plain:?}");
    assert!(
        !plain.contains('+'),
        "cap applied below the boundary: {plain:?}"
    );
}

#[test]
fn badge_clears_once_the_worker_is_viewed() {
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    absorb_feed(&mut app, &[feed_of("alpha", 5)]);
    assert_eq!(unread_for(&app, "alpha"), 5);
    assert!(strip_escapes(&frame_text(&app, 80, 24, false)).contains("•5"));

    mark_viewed(&mut app, "alpha");
    assert_eq!(unread_for(&app, "alpha"), 0);
    let plain = strip_escapes(&frame_text(&app, 80, 24, false));
    assert!(
        !plain.contains('•'),
        "badge survived after the worker was viewed: {plain:?}"
    );
}

#[test]
fn badge_survives_a_refresh_with_no_growth() {
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    absorb_feed(&mut app, &[feed_of("alpha", 7)]);
    let first = strip_escapes(&frame_text(&app, 80, 24, false));
    assert!(first.contains("•7"));
    // A pass that measured the same files must not reset or grow the
    // figure: the badge is a difference between maps, not a per-pass flag.
    absorb_feed(&mut app, &[feed_of("alpha", 7)]);
    absorb_feed(&mut app, &[feed_of("alpha", 7)]);
    assert_eq!(unread_for(&app, "alpha"), 7);
    assert_eq!(strip_escapes(&frame_text(&app, 80, 24, false)), first);
}

#[test]
fn a_badge_does_not_make_an_idle_tick_write() {
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    absorb_feed(&mut app, &[feed_of("alpha", 9)]);
    let frame = compose(&app, 80, 24);
    let mut out = String::new();
    paint(&frame, Some(&frame), &mut out);
    assert!(out.is_empty(), "null repaint wrote {} bytes", out.len());
    // And the badge is still on the row it was painted into.
    assert!(strip_escapes(&frame_text(&app, 80, 24, false)).contains("•9"));
}

#[test]
fn a_vanished_worker_drops_its_badge_state() {
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    absorb_feed(&mut app, &[feed_of("alpha", 3), feed_of("beta", 1)]);
    assert_eq!(unread_for(&app, "alpha"), 3);
    absorb_feed(&mut app, &[feed_of("beta", 1)]);
    assert_eq!(unread_for(&app, "alpha"), 0);
    assert_eq!(app.feed.len(), 1, "counts outlived their record");
}

#[test]
fn a_new_record_does_not_clear_a_cleared_badge() {
    // The map is updated in place instead of rebuilt, so a pass that gains a
    // record must still keep the "read so far" figure of the workers that
    // stayed. Rebuilding the map got this right by accident; the in-place
    // path has to prune only the names that actually left.
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    absorb_feed(&mut app, &[feed_of("alpha", 5)]);
    mark_viewed(&mut app, "alpha");
    assert_eq!(unread_for(&app, "alpha"), 0);
    absorb_feed(&mut app, &[feed_of("alpha", 5), feed_of("beta", 2)]);
    assert_eq!(unread_for(&app, "alpha"), 0, "alpha's figure was re-read");
    assert_eq!(unread_for(&app, "beta"), 2, "a new record is unread");
}

#[test]
fn a_rotated_channel_does_not_freeze_the_badge() {
    let mut app = filter_app(vec![worker_named("alpha", "running")]);
    absorb_feed(&mut app, &[feed_of("alpha", 5000)]);
    mark_viewed(&mut app, "alpha");
    // The message log rotated: the append that did it is the only new line.
    absorb_feed(&mut app, &[feed_of("alpha", 11)]);
    assert_eq!(unread_for(&app, "alpha"), 1);
    absorb_feed(&mut app, &[feed_of("alpha", 13)]);
    assert_eq!(unread_for(&app, "alpha"), 3);
}
