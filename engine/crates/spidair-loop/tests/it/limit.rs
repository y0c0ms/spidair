//! The bound: a count of rounds and a deadline, as omp's `loop-limit.ts` runs them.

use spidair_loop::limit::{Bound, Limit, describe_duration, short_duration};

#[test]
fn a_count_bound_allows_exactly_its_rounds() {
    let mut bound = Limit::Iterations(10).start(0.0);
    assert_eq!(
        bound,
        Bound::Iterations {
            initial: 10,
            remaining: 10
        }
    );
    assert!(!bound.reached(0.0));
    for round in 1..=10 {
        assert!(bound.take_round(0.0), "round {round} was refused");
    }
    assert!(bound.reached(0.0));
    assert!(!bound.take_round(0.0), "an eleventh round ran");
    assert_eq!(bound.limit(), Limit::Iterations(10));
}

#[test]
fn the_count_label_counts_the_rounds_used() {
    let mut bound = Limit::Iterations(10).start(0.0);
    assert_eq!(bound.label(0.0), "0/10");
    for _ in 0..3 {
        assert!(bound.take_round(0.0));
    }
    assert_eq!(bound.label(0.0), "3/10");
    assert!(!bound.reached(0.0));
    assert_eq!(
        Bound::Iterations {
            initial: 1,
            remaining: 0
        }
        .label(0.0),
        "1/1"
    );
}

#[test]
fn a_duration_bound_never_consumes_and_stops_at_its_deadline() {
    let mut bound = Limit::Duration { ms: 600_000 }.start(0.0);
    assert_eq!(
        bound,
        Bound::Duration {
            ms: 600_000,
            deadline_ms: 600_000.0
        }
    );
    assert_eq!(bound.label(0.0), "10m left");
    assert!(bound.take_round(0.0));
    assert!(bound.take_round(0.0), "a duration is spent by the clock, not by rounds");
    assert_eq!(bound.label(360_000.0), "4m left");
    assert_eq!(bound.label(541_000.0), "59s left");
    assert!(!bound.reached(599_999.0));
    assert!(bound.reached(600_000.0));
    assert!(!bound.take_round(600_000.0));
    assert_eq!(bound.label(900_000.0), "0ms left");
    assert_eq!(bound.limit(), Limit::Duration { ms: 600_000 });
}

#[test]
fn a_deadline_starts_at_the_given_clock() {
    let bound = Limit::Duration { ms: 90_000 }.start(1_000.0);
    assert_eq!(bound.label(1_000.0), "90s left");
    assert_eq!(bound.label(91_000.0), "0ms left");
    assert!(bound.reached(91_000.0));
}

#[test]
fn describe_words_follow_omp() {
    assert_eq!(Limit::Iterations(10).describe(), "10 iterations");
    assert_eq!(Limit::Iterations(1).describe(), "1 iteration");
    assert_eq!(Limit::Duration { ms: 600_000 }.describe(), "10 minutes");
    assert_eq!(Limit::Duration { ms: 3_600_000 }.describe(), "1 hour");
    assert_eq!(Limit::Duration { ms: 30_000 }.describe(), "30 seconds");
    assert_eq!(Limit::Duration { ms: 90_000 }.describe(), "90 seconds");
    assert_eq!(Limit::Duration { ms: 600_000 }.start(0.0).describe(), "10 minutes");
    assert_eq!(Limit::Iterations(3).start(5.0).describe(), "3 iterations");
}

#[test]
fn describe_durations_keep_a_fraction_of_a_second() {
    assert_eq!(describe_duration(1_500), "1.5 seconds");
    assert_eq!(describe_duration(7_200_000), "2 hours");
}

#[test]
fn short_durations_use_whole_units() {
    assert_eq!(short_duration(45_000), "45s");
    assert_eq!(short_duration(600_000), "10m");
    assert_eq!(short_duration(7_200_000), "2h");
    // A fraction of a minute falls to seconds, and of a second to milliseconds: never round time away.
    assert_eq!(short_duration(90_000), "90s");
    assert_eq!(short_duration(1_500), "1500ms");
    assert_eq!(short_duration(500), "500ms");
}
