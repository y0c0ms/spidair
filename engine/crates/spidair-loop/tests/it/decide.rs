//! The decide-after-yield function: one test per stop rule, in the order the engine checks them.

use spidair_loop::condition::{Condition, ConditionRun, Verdict, evaluate};
use spidair_loop::decide::{Cause, Decision, Engine, Facts, Stop};
use spidair_loop::limit::Limit;

/// The facts of a yield with nothing to stop it.
fn facts() -> Facts<'static> {
    Facts {
        aborted: false,
        paused: false,
        plan: None,
        condition: None,
        fingerprint: "",
        next: "keep going".to_owned(),
    }
}

/// The stop this decision is, or a panic naming what came back instead.
fn stop(decision: Decision) -> Stop {
    match decision {
        Decision::Stop(stop) => stop,
        other => panic!("expected a stop, got {other:?}"),
    }
}

/// The text this decision continues with, or a panic naming what came back instead.
fn continued(decision: Decision) -> String {
    match decision {
        Decision::Continue(text) => text,
        other => panic!("expected a continuation, got {other:?}"),
    }
}

/// A verdict as the caller would report it for the condition `until 'cargo test'`.
fn verdict(exit_code: Option<i32>) -> Verdict {
    let condition = Condition {
        command: "cargo test".to_owned(),
        until: true,
    };
    let run = ConditionRun {
        exit_code,
        ..ConditionRun::default()
    };
    evaluate(&condition, &run, 30_000)
}

#[test]
fn an_aborted_run_stops_first() {
    let mut engine = Engine::new(Some(Limit::Iterations(10).start(0.0)));
    let facts = Facts {
        aborted: true,
        ..facts()
    };
    let stop = stop(engine.decide_after_yield(facts, 0.0));
    assert_eq!(stop.cause, Cause::Aborted);
    assert_eq!(stop.cause.as_str(), "aborted");
    assert_eq!(stop.text, "The run was aborted. Loop mode disabled.");
    assert_eq!(engine.rounds(), 0);
}

#[test]
fn a_paused_loop_waits_and_keeps_its_state() {
    let mut engine = Engine::new(Some(Limit::Iterations(10).start(0.0)));
    let stopping = Facts {
        paused: true,
        ..facts()
    };
    assert_eq!(
        engine.decide_after_yield(stopping, 0.0),
        Decision::Wait("the loop is paused".to_owned())
    );
    assert_eq!(engine.rounds(), 0);
    assert_eq!(engine.label(0.0).as_deref(), Some("0/10"));
}

#[test]
fn the_callers_condition_stop_is_passed_through() {
    let mut engine = Engine::new(None);
    let stopping = Facts {
        condition: Some(verdict(Some(0))),
        ..facts()
    };
    let stop = stop(engine.decide_after_yield(stopping, 0.0));
    assert_eq!(stop.cause, Cause::Condition);
    assert_eq!(
        stop.text,
        "Loop condition `cargo test` is now satisfied. Loop mode disabled."
    );
    assert_eq!(engine.rounds(), 0);
}

#[test]
fn a_cancelled_condition_stops_as_aborted() {
    let mut engine = Engine::new(None);
    let cancelled = Facts {
        condition: Some(Verdict::Aborted),
        ..facts()
    };
    let stop = stop(engine.decide_after_yield(cancelled, 0.0));
    assert_eq!(stop.cause, Cause::Aborted);
    assert_eq!(stop.text, "Loop condition cancelled. Loop mode disabled.");
}

#[test]
fn a_continuing_condition_lets_the_loop_go_on() {
    let mut engine = Engine::new(None);
    let going = Facts {
        condition: Some(verdict(Some(1))),
        ..facts()
    };
    assert_eq!(
        engine.decide_after_yield(going, 0.0),
        Decision::Continue("keep going".to_owned())
    );
    assert_eq!(engine.rounds(), 1);
}

#[test]
fn the_callers_plan_stop_wins_over_the_bound() {
    let mut engine = Engine::new(Some(Limit::Iterations(10).start(0.0)));
    let done = Facts {
        plan: Some(Stop::new(Cause::Plan, "The todo list is done. Loop mode disabled.")),
        ..facts()
    };
    let stop = stop(engine.decide_after_yield(done, 0.0));
    assert_eq!(stop.cause, Cause::Plan);
    assert_eq!(stop.cause.as_str(), "plan");
    assert_eq!(engine.rounds(), 0);
}

#[test]
fn a_count_of_two_allows_exactly_two_continuations() {
    let mut engine = Engine::new(Some(Limit::Iterations(2).start(0.0)));
    assert_eq!(engine.label(0.0).as_deref(), Some("0/2"));
    assert_eq!(continued(engine.decide_after_yield(facts(), 0.0)), "keep going");
    assert_eq!(engine.label(0.0).as_deref(), Some("1/2"));
    assert_eq!(engine.rounds(), 1);
    assert_eq!(continued(engine.decide_after_yield(facts(), 0.0)), "keep going");
    assert_eq!(engine.rounds(), 2);
    let stop = stop(engine.decide_after_yield(facts(), 0.0));
    assert_eq!(stop.cause, Cause::Count);
    assert_eq!(stop.text, "Loop limit reached. Loop mode disabled.");
    assert_eq!(engine.rounds(), 2);
}

#[test]
fn the_footer_label_of_a_count_runs_from_zero_to_the_count() {
    let mut engine = Engine::new(Some(Limit::Iterations(10).start(0.0)));
    assert_eq!(engine.label(0.0).as_deref(), Some("0/10"));
    continued(engine.decide_after_yield(facts(), 0.0));
    assert_eq!(engine.label(0.0).as_deref(), Some("1/10"));
    assert_eq!(engine.bound().map(|bound| bound.limit()), Some(Limit::Iterations(10)));
}

#[test]
fn a_deadline_stops_at_its_clock_and_not_before() {
    let mut engine = Engine::new(Some(Limit::Duration { ms: 60_000 }.start(0.0)));
    assert_eq!(engine.label(0.0).as_deref(), Some("1m left"));
    assert_eq!(continued(engine.decide_after_yield(facts(), 30_000.0)), "keep going");
    let late = stop(engine.decide_after_yield(facts(), 60_000.0));
    assert_eq!(late.cause, Cause::Duration);
    assert_eq!(late.text, "Loop time limit reached. Loop mode disabled.");
}

#[test]
fn the_stall_rule_stops_after_two_rounds_without_progress() {
    let mut engine = Engine::new(None);
    let same = || Facts {
        fingerprint: "todo:2 open",
        ..facts()
    };
    assert_eq!(continued(engine.decide_after_yield(same(), 0.0)), "keep going");
    assert_eq!(continued(engine.decide_after_yield(same(), 0.0)), "keep going");
    let stop = stop(engine.decide_after_yield(same(), 0.0));
    assert_eq!(stop.cause, Cause::Stall);
    assert_eq!(stop.cause.as_str(), "stall");
    assert_eq!(stop.text, "No progress across 2 rounds. Loop mode disabled.");
    assert_eq!(engine.stall().fingerprint(), Some("todo:2 open"));
}

#[test]
fn a_changed_fingerprint_keeps_the_loop_going() {
    let mut engine = Engine::new(None);
    for fingerprint in ["a", "a", "b", "b"] {
        let going = Facts { fingerprint, ..facts() };
        assert_eq!(continued(engine.decide_after_yield(going, 0.0)), "keep going");
    }
    let third = Facts {
        fingerprint: "b",
        ..facts()
    };
    assert_eq!(stop(engine.decide_after_yield(third, 0.0)).cause, Cause::Stall);
}

#[test]
fn an_empty_fingerprint_is_not_a_progress_signal() {
    let mut engine = Engine::new(None);
    for _ in 0..5 {
        assert_eq!(continued(engine.decide_after_yield(facts(), 0.0)), "keep going");
    }
    assert_eq!(engine.stall(), &spidair_loop::StallTracker::default());
    assert_eq!(engine.rounds(), 5);
}

#[test]
fn a_fingerprint_recorded_without_a_round_is_the_one_the_rule_compares() {
    let mut engine = Engine::new(None);
    engine.stall_mut().set_fingerprint("todo:1 open");
    assert_eq!(engine.stall().fingerprint(), Some("todo:1 open"));
    assert_eq!(engine.stall().unchanged(), 0, "recording a fingerprint counts no round");
    assert_eq!(engine.rounds(), 0);
    let same = Facts {
        fingerprint: "todo:1 open",
        ..facts()
    };
    assert_eq!(continued(engine.decide_after_yield(same, 0.0)), "keep going");
    assert_eq!(
        engine.stall().unchanged(),
        1,
        "the recorded fingerprint is the one observed"
    );
    engine.stall_mut().reset();
    assert_eq!(engine.stall(), &spidair_loop::StallTracker::default());
}

#[test]
fn no_bound_means_no_label_and_no_count_stop() {
    let mut engine = Engine::new(None);
    assert_eq!(engine.label(0.0), None);
    assert_eq!(engine.bound(), None);
    assert_eq!(continued(engine.decide_after_yield(facts(), 0.0)), "keep going");
}

#[test]
fn the_cause_names_are_the_wire_names() {
    assert_eq!(Cause::Count.as_str(), "count");
    assert_eq!(Cause::Duration.as_str(), "duration");
    assert_eq!(Cause::Condition.as_str(), "condition");
    assert_eq!(Cause::Aborted.as_str(), "aborted");
    assert_eq!(Cause::Error.as_str(), "error");
    assert_eq!(Stop::new(Cause::Error, "x").text, "x");
}
