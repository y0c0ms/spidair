//! The condition's verdict for every exit status, plus the timeout, the cancel and a command that never started.

use spidair_loop::condition::{Condition, ConditionRun, Verdict, evaluate};
use spidair_loop::{Cause, Stop};

/// `--until 'cargo test'`.
fn until() -> Condition {
    Condition {
        command: "cargo test".to_owned(),
        until: true,
    }
}

/// `--while 'cargo test'`.
fn while_() -> Condition {
    Condition {
        command: "cargo test".to_owned(),
        until: false,
    }
}

/// A run that ended with `exit_code` and said nothing.
fn ran(exit_code: Option<i32>) -> ConditionRun {
    ConditionRun {
        exit_code,
        ..ConditionRun::default()
    }
}

/// A condition stop with the given text.
fn stop(text: &str) -> Verdict {
    Verdict::Stop(Stop::new(Cause::Condition, text))
}

#[test]
fn describe_names_the_polarity() {
    assert_eq!(until().describe(), "until `cargo test` succeeds");
    assert_eq!(while_().describe(), "while `cargo test` succeeds");
}

#[test]
fn the_label_is_one_short_line() {
    assert_eq!(until().label(), "until cargo test");
    assert_eq!(while_().label(), "while cargo test");
    let two_lines = Condition {
        command: "\n  cargo   test  \ngit diff --quiet".to_owned(),
        until: false,
    };
    assert_eq!(two_lines.label(), "while cargo test");
    let long = Condition {
        command: "cargo test --all-targets --all-features -- --nocapture --test-threads=1".to_owned(),
        until: true,
    };
    assert_eq!(long.label(), format!("until {}", &long.command[..40]));
}

#[test]
fn exit_zero_is_true() {
    assert_eq!(
        evaluate(&until(), &ran(Some(0)), 30_000),
        stop("Loop condition `cargo test` is now satisfied. Loop mode disabled.")
    );
    assert_eq!(evaluate(&while_(), &ran(Some(0)), 30_000), Verdict::Continue);
}

#[test]
fn exit_one_is_false() {
    assert_eq!(evaluate(&until(), &ran(Some(1)), 30_000), Verdict::Continue);
    assert_eq!(
        evaluate(&while_(), &ran(Some(1)), 30_000),
        stop("Loop condition `cargo test` no longer holds. Loop mode disabled.")
    );
}

#[test]
fn a_higher_exit_is_a_broken_condition_not_a_no() {
    let expected = stop("Loop condition `cargo test` failed (exit 2). Loop mode disabled.");
    assert_eq!(evaluate(&until(), &ran(Some(2)), 30_000), expected);
    assert_eq!(evaluate(&while_(), &ran(Some(2)), 30_000), expected);
    let not_found = stop("Loop condition `cargo test` failed (exit 127). Loop mode disabled.");
    assert_eq!(evaluate(&while_(), &ran(Some(127)), 30_000), not_found);
}

#[test]
fn no_exit_status_is_a_broken_condition() {
    assert_eq!(
        evaluate(&while_(), &ran(None), 30_000),
        stop("Loop condition `cargo test` failed (no exit status). Loop mode disabled.")
    );
}

#[test]
fn a_broken_condition_quotes_the_first_output_line_once() {
    let run = ConditionRun {
        exit_code: Some(2),
        output: "\n\n  error: cannot   find crate `nope`  \nsecond line\n".to_owned(),
        ..ConditionRun::default()
    };
    let Verdict::Stop(stop) = evaluate(&until(), &run, 30_000) else {
        panic!("a broken condition must stop");
    };
    assert_eq!(
        stop.text,
        "Loop condition `cargo test` failed (exit 2): error: cannot find crate `nope`. Loop mode disabled."
    );
    assert_eq!(stop.cause, Cause::Condition);
    assert_eq!(stop.text.matches("cannot find").count(), 1);
    assert!(!stop.text.contains("second line"));
}

#[test]
fn a_long_output_line_is_cut_at_two_hundred_characters() {
    let run = ConditionRun {
        exit_code: Some(3),
        output: "x".repeat(500),
        ..ConditionRun::default()
    };
    let Verdict::Stop(stop) = evaluate(&while_(), &run, 30_000) else {
        panic!("a broken condition must stop");
    };
    let quoted = stop
        .text
        .strip_prefix("Loop condition `cargo test` failed (exit 3): ")
        .and_then(|rest| rest.strip_suffix(". Loop mode disabled."))
        .unwrap_or_default();
    assert_eq!(quoted.len(), 200);
}

#[test]
fn a_timeout_names_the_deadline_in_short_units() {
    let run = ConditionRun {
        timed_out: true,
        cancelled: true,
        ..ConditionRun::default()
    };
    assert_eq!(
        evaluate(&until(), &run, 30_000),
        stop("Loop condition `cargo test` timed out after 30s. Loop mode disabled.")
    );
    assert_eq!(
        evaluate(&until(), &run, 500),
        stop("Loop condition `cargo test` timed out after 500ms. Loop mode disabled.")
    );
}

#[test]
fn a_cancel_is_an_abort_without_text() {
    let run = ConditionRun {
        cancelled: true,
        ..ConditionRun::default()
    };
    assert_eq!(evaluate(&until(), &run, 30_000), Verdict::Aborted);
}

#[test]
fn a_command_that_never_started_says_why() {
    let run = ConditionRun {
        start_error: Some("No such file or directory (os error 2)\ncargo: not found".to_owned()),
        ..ConditionRun::default()
    };
    assert_eq!(
        evaluate(&until(), &run, 30_000),
        stop("Loop condition `cargo test` could not run: No such file or directory (os error 2). Loop mode disabled.")
    );
}
