//! away's unchanged-progress rule: the count, the threshold and the tracker both engines keep.

use spidair_loop::stall::{MAX_UNCHANGED_ROUNDS, StallTracker, next_unchanged, stalled};

#[test]
fn a_new_fingerprint_resets_the_count() {
    assert_eq!(next_unchanged(None, 0, "a"), 0);
    assert_eq!(next_unchanged(Some("a"), 0, "a"), 1);
    assert_eq!(next_unchanged(Some("a"), 1, "b"), 0);
    assert_eq!(next_unchanged(None, 4, "a"), 0);
}

#[test]
fn the_rule_stalls_at_two_unchanged_rounds() {
    assert_eq!(MAX_UNCHANGED_ROUNDS, 2);
    assert!(!stalled(0));
    assert!(!stalled(1));
    assert!(stalled(2));
    assert!(stalled(3));
}

#[test]
fn the_tracker_counts_repeats() {
    let mut tracker = StallTracker::default();
    assert_eq!(tracker.fingerprint(), None);
    assert_eq!(tracker.observe("todo:open"), 0);
    assert_eq!(tracker.unchanged(), 0);
    assert_eq!(tracker.fingerprint(), Some("todo:open"));
    assert!(!tracker.stalled());
    assert_eq!(tracker.observe("todo:open"), 1);
    assert!(!tracker.stalled());
    assert_eq!(tracker.observe("todo:open"), 2);
    assert!(tracker.stalled());
    assert_eq!(tracker.observe("todo:done"), 0);
    assert!(!tracker.stalled());
}

#[test]
fn set_fingerprint_records_without_counting_a_round() {
    let mut tracker = StallTracker::default();
    tracker.set_fingerprint("asked for the list");
    assert_eq!(tracker.unchanged(), 0);
    assert_eq!(tracker.fingerprint(), Some("asked for the list"));
    assert_eq!(tracker.observe("asked for the list"), 1);
}

#[test]
fn reset_forgets_the_fingerprint_and_the_count() {
    let mut tracker = StallTracker::default();
    tracker.observe("a");
    tracker.observe("a");
    tracker.reset();
    assert_eq!(tracker, StallTracker::default());
    assert_eq!(tracker.unchanged(), 0);
    assert_eq!(tracker.fingerprint(), None);
    assert!(!tracker.stalled());
}

#[test]
fn restore_sets_the_fingerprint_and_the_count_together() {
    let mut tracker = StallTracker::default();
    tracker.restore(Some("todo:open".into()), 1);
    assert_eq!(tracker.fingerprint(), Some("todo:open"));
    assert_eq!(tracker.unchanged(), 1);
    // The count carries over: the next round that repeats the fingerprint is the one that stalls.
    assert_eq!(tracker.observe("todo:open"), 2);
    assert!(tracker.stalled());
    tracker.restore(None, 0);
    assert_eq!(tracker, StallTracker::default());
}
