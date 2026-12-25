//! Budget: run and session scopes, `start_run`, `on_turn` warnings, `before_turn` refusals.

use spidair_budget::{Budget, Kind, Limits};
use spidair_types::{Cost, ModelCost, Usage};

fn one_turn() -> Usage {
    Usage {
        input: 1,
        ..Usage::default()
    }
}

fn turns(n: u32) -> Limits {
    Limits {
        max_turns: Some(n),
        ..Limits::NONE
    }
}

#[test]
fn start_run_resets_the_run_and_keeps_the_session() {
    let mut b = Budget::new();
    for _ in 0..3 {
        b.on_turn(&one_turn(), None, &Limits::NONE, &Limits::NONE);
    }
    assert_eq!((b.run().turns(), b.session().turns()), (3, 3));
    b.start_run();
    assert_eq!((b.run().turns(), b.session().turns()), (0, 3));
    b.on_turn(&one_turn(), None, &Limits::NONE, &Limits::NONE);
    assert_eq!((b.run().turns(), b.session().turns()), (1, 4));
}

#[test]
fn run_limit_stops_the_run_and_a_new_run_starts_clean() {
    let mut b = Budget::new();
    b.start_run();
    let (run, session) = (turns(2), Limits::NONE);
    b.on_turn(&one_turn(), None, &run, &session);
    assert!(b.before_turn(&run, &session).is_ok());
    b.on_turn(&one_turn(), None, &run, &session);
    let err = b.before_turn(&run, &session).unwrap_err();
    assert_eq!(err, "run budget exceeded: turns 2/2, the run is stopped");

    b.start_run();
    assert!(b.before_turn(&run, &session).is_ok());
}

#[test]
fn session_limit_stops_every_later_run_and_the_message_names_the_session() {
    let mut b = Budget::new();
    let session = turns(3);
    for _ in 0..3 {
        b.start_run();
        b.on_turn(&one_turn(), None, &Limits::NONE, &session);
    }
    b.start_run();
    let err = b.before_turn(&Limits::NONE, &session).unwrap_err();
    assert!(err.starts_with("session budget exceeded: turns 3/3"), "{err}");
}

#[test]
fn run_and_session_limits_are_separate_checks() {
    let mut b = Budget::new();
    let (run, session) = (turns(5), turns(2));
    b.on_turn(&one_turn(), None, &run, &session);
    b.on_turn(&one_turn(), None, &run, &session);
    // The session is at its limit; the run is not.
    let err = b.before_turn(&run, &session).unwrap_err();
    assert!(err.starts_with("session budget exceeded"), "{err}");
    b.start_run();
    assert!(b.before_turn(&run, &session).is_err(), "session still over");
}

#[test]
fn on_turn_returns_warnings_for_either_scope_once() {
    let mut b = Budget::new();
    let limits = turns(10);
    let mut seen = Vec::new();
    for _ in 0..8 {
        seen.extend(b.on_turn(&one_turn(), None, &limits, &limits));
    }
    // Run and session both reach 80% on the 8th turn: one notice each.
    assert_eq!(seen.len(), 2);
    assert!(
        seen.iter()
            .all(|n| n.kind == Kind::Turns && n.message == "budget: turns 8/10 (80%)")
    );
    assert_eq!(
        b.on_turn(&one_turn(), None, &limits, &limits),
        Vec::new(),
        "no repeat at 90%"
    );
}

#[test]
fn session_warning_does_not_repeat_in_a_new_run() {
    let mut b = Budget::new();
    let session = turns(10);
    let mut warnings = 0;
    for _ in 0..4 {
        b.start_run();
        for _ in 0..2 {
            warnings += b.on_turn(&one_turn(), None, &Limits::NONE, &session).len();
        }
    }
    assert_eq!(warnings, 1, "the session warns once, at its 8th turn");
}

#[test]
fn on_turn_prices_the_turn_for_both_scopes() {
    let price = ModelCost {
        input: 2.0,
        ..ModelCost::default()
    };
    let usage = Usage {
        input: 500_000,
        ..Usage::default()
    };
    let mut b = Budget::new();
    b.start_run();
    b.on_turn(&usage, Some(&price), &Limits::NONE, &Limits::NONE);
    assert!((b.run().cost_usd() - 1.0).abs() < 1e-9);
    assert!((b.session().cost_usd() - 1.0).abs() < 1e-9);
}

#[test]
fn cost_limit_refuses_the_next_request_when_the_provider_reported_cost() {
    let mut b = Budget::new();
    let limits = Limits {
        max_cost_usd: Some(0.5),
        ..Limits::NONE
    };
    let mut usage = one_turn();
    usage.cost = Cost {
        total: 0.6,
        total_from_provider: Some(true),
        ..Cost::default()
    };
    b.on_turn(&usage, None, &limits, &Limits::NONE);
    let err = b.before_turn(&limits, &Limits::NONE).unwrap_err();
    assert_eq!(err, "run budget exceeded: cost $0.60/$0.50, the run is stopped");
}

#[test]
fn before_turn_is_ok_with_no_limits_or_below_them() {
    let mut b = Budget::new();
    b.on_turn(&one_turn(), None, &Limits::NONE, &Limits::NONE);
    assert!(b.before_turn(&Limits::NONE, &Limits::NONE).is_ok());
    assert!(b.before_turn(&turns(2), &turns(2)).is_ok());
}

#[test]
fn remaining_is_the_run_scope_left_and_a_spent_axis_is_zero() {
    let mut b = Budget::new();
    let limits = Limits {
        max_turns: Some(3),
        max_tokens: Some(10),
        max_cost_usd: Some(1.0),
    };
    b.on_turn(&one_turn(), None, &limits, &Limits::NONE);
    assert_eq!(
        b.remaining(&limits),
        Limits {
            max_turns: Some(2),
            max_tokens: Some(9),
            max_cost_usd: Some(1.0),
        }
    );
    b.on_turn(&one_turn(), None, &limits, &Limits::NONE);
    b.on_turn(&one_turn(), None, &limits, &Limits::NONE);
    assert_eq!(b.remaining(&limits).max_turns, Some(0));
    // The session is not what a child gets: a new run has its full remainder again.
    b.start_run();
    assert_eq!(b.remaining(&limits).max_turns, Some(3));
}

#[test]
fn an_unpriced_model_under_a_cost_limit_says_so_once_per_run() {
    let limits = Limits {
        max_cost_usd: Some(0.5),
        ..Limits::NONE
    };
    let mut b = Budget::new();
    let mut said = Vec::new();
    for _ in 0..2 {
        b.start_run();
        for _ in 0..3 {
            said.extend(b.on_turn(&one_turn(), None, &limits, &Limits::NONE));
        }
    }
    let messages: Vec<&str> = said.iter().map(|n| n.message.as_str()).collect();
    assert_eq!(
        messages, ["budget: cost limit cannot be enforced: model has no price"; 2],
        "once in each run"
    );
    assert!(
        b.before_turn(&limits, &Limits::NONE).is_ok(),
        "an unknown cost never stops a run"
    );
}

#[test]
fn no_cost_notice_without_a_cost_limit() {
    let mut b = Budget::new();
    b.start_run();
    let notices = b.on_turn(&one_turn(), None, &Limits::NONE, &Limits::NONE);
    assert_eq!(notices.len(), 0);
    assert_eq!(b.run().cost_unknown_turns(), 1);
}
