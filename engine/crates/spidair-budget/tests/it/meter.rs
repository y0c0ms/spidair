//! Meter: totals, cost sources, exact boundaries, several limits, warn once.

use spidair_budget::{Kind, Limits, Meter, Status};
use spidair_types::{Cost, ModelCost, Usage};

fn usage(input: u64, output: u64) -> Usage {
    Usage {
        input,
        output,
        ..Usage::default()
    }
}

/// A response whose cost the provider reported.
fn priced(input: u64, output: u64, total: f64) -> Usage {
    let mut u = usage(input, output);
    u.cost = Cost {
        total,
        total_from_provider: Some(true),
        ..Cost::default()
    };
    u
}

fn turns(n: u32) -> Limits {
    Limits {
        max_turns: Some(n),
        ..Limits::NONE
    }
}

fn tokens(n: u64) -> Limits {
    Limits {
        max_tokens: Some(n),
        ..Limits::NONE
    }
}

fn cost(n: f64) -> Limits {
    Limits {
        max_cost_usd: Some(n),
        ..Limits::NONE
    }
}

fn turns_at(m: &mut Meter, n: u32) {
    for _ in 0..n {
        m.record_turn(&usage(1, 0), None);
    }
}

#[test]
fn totals_count_turns_tokens_and_cost() {
    let mut m = Meter::default();
    m.record_turn(&priced(100, 50, 0.25), None);
    m.record_turn(&priced(10, 5, 0.75), None);
    assert_eq!(m.turns(), 2);
    assert_eq!(m.tokens(), 165);
    assert!((m.cost_usd() - 1.0).abs() < 1e-12);
    assert_eq!(m.cost_unknown_turns(), 0);
}

#[test]
fn cache_reads_are_excluded_and_cache_writes_counted() {
    let mut m = Meter::default();
    let u = Usage {
        input: 10,
        output: 20,
        cache_read: 1_000_000,
        cache_write: 300,
        ..Usage::default()
    };
    m.record_turn(&priced(0, 0, 0.0), None);
    m.record_turn(&u, None);
    assert_eq!(m.tokens(), 330);
}

#[test]
fn cost_comes_from_the_price_when_the_usage_has_none() {
    let price = ModelCost {
        input: 3.0,
        output: 15.0,
        cache_read: 0.3,
        cache_write: 3.75,
        tiers: None,
    };
    let u = Usage {
        input: 1_000_000,
        output: 100_000,
        cache_read: 2_000_000,
        cache_write: 1_000_000,
        ..Usage::default()
    };
    let mut m = Meter::default();
    m.record_turn(&u, Some(&price));
    // 3 + 1.5 + 0.6 + 3.75
    assert!((m.cost_usd() - 8.85).abs() < 1e-9, "{}", m.cost_usd());
    assert_eq!(m.cost_unknown_turns(), 0);
}

#[test]
fn a_filled_usage_cost_wins_over_the_price() {
    let price = ModelCost {
        input: 1000.0,
        output: 1000.0,
        cache_read: 0.0,
        cache_write: 0.0,
        tiers: None,
    };
    let mut m = Meter::default();
    m.record_turn(&priced(1_000_000, 0, 0.5), Some(&price));
    assert!((m.cost_usd() - 0.5).abs() < 1e-12);
}

#[test]
fn a_free_model_is_known_to_cost_zero() {
    let free = ModelCost::default();
    let mut m = Meter::default();
    m.record_turn(&usage(500, 500), Some(&free));
    assert_eq!(m.cost_usd(), 0.0);
    assert_eq!(m.cost_unknown_turns(), 0);
}

#[test]
fn a_cost_computed_without_a_price_is_unknown_not_zero() {
    // `calculate_cost` fills `Some(false)` even for a model with no prices: that total is zero, not a known cost.
    let mut computed = usage(100, 100);
    computed.cost.total_from_provider = Some(false);
    let mut m = Meter::default();
    m.record_turn(&computed, None);
    assert_eq!(m.cost_unknown_turns(), 1);
    assert_eq!(m.cost_usd(), 0.0);
    assert!(
        matches!(m.check(&cost(0.5)), Status::Ok),
        "no cost is known, so no cost limit applies"
    );
}

#[test]
fn a_computed_cost_with_a_price_is_used_as_it_is() {
    let price = ModelCost {
        input: 1.0,
        ..ModelCost::default()
    };
    let mut computed = usage(1_000_000, 0);
    computed.cost = Cost {
        total: 2.5,
        total_from_provider: Some(false),
        ..Cost::default()
    };
    let mut m = Meter::default();
    m.record_turn(&computed, Some(&price));
    assert_eq!(m.cost_unknown_turns(), 0);
    assert!(
        (m.cost_usd() - 2.5).abs() < 1e-12,
        "tiers applied by the caller's usage cost stay"
    );
}

#[test]
fn cost_unknown_turns_are_counted_and_left_out_of_the_total() {
    let mut m = Meter::default();
    m.record_turn(&usage(100, 100), None);
    m.record_turn(&priced(0, 0, 0.2), None);
    m.record_turn(&usage(100, 100), None);
    assert_eq!(m.turns(), 3);
    assert_eq!(m.tokens(), 400);
    assert_eq!(m.cost_unknown_turns(), 2);
    assert!((m.cost_usd() - 0.2).abs() < 1e-12);
}

#[test]
fn turns_at_79_9_percent_are_ok_and_at_80_warn() {
    let limits = turns(1000);
    let mut m = Meter::default();
    turns_at(&mut m, 799);
    assert_eq!(m.check(&limits), Status::Ok);
    m.record_turn(&usage(1, 0), None);
    let Status::Warn(notices) = m.check(&limits) else {
        panic!("expected a warning at 80%")
    };
    assert_eq!(notices[0].message, "budget: turns 800/1000 (80%)");
    assert_eq!(notices[0].kind, Kind::Turns);
}

#[test]
fn tokens_boundary_is_exact_in_integers() {
    let mut m = Meter::default();
    m.record_turn(&usage(79_999, 0), None);
    assert_eq!(m.check(&tokens(100_000)), Status::Ok);
    m.record_turn(&usage(1, 0), None);
    assert!(matches!(m.check(&tokens(100_000)), Status::Warn(_)));
}

#[test]
fn reaching_the_limit_is_exceeded_and_the_message_says_so() {
    let mut m = Meter::default();
    turns_at(&mut m, 9);
    assert!(matches!(m.check(&turns(10)), Status::Warn(_)));
    m.record_turn(&usage(1, 0), None);
    let Status::Exceeded(n) = m.check(&turns(10)) else {
        panic!("expected exceeded at 100%")
    };
    assert_eq!(n.message, "budget exceeded: turns 10/10, the run is stopped");
    assert_eq!((n.used, n.limit), (10.0, 10.0));
    m.record_turn(&usage(1, 0), None);
    assert!(matches!(m.check(&turns(10)), Status::Exceeded(_)));
}

#[test]
fn cost_boundaries_hold_with_decimal_amounts() {
    let mut m = Meter::default();
    // 0.1 + 0.2 + 0.3 is not exactly 0.6 in binary; the 80% and 100% edges must still be hit.
    for c in [0.1, 0.2, 0.3] {
        m.record_turn(&priced(0, 0, c), None);
    }
    assert!(matches!(m.check(&cost(0.75)), Status::Warn(_)), "0.6 of 0.75 is 80%");
    assert!(matches!(m.check(&cost(0.6)), Status::Exceeded(_)), "0.6 of 0.6 is 100%");
    assert_eq!(m.check(&cost(1.0)), Status::Ok, "60% is below the warning");
}

#[test]
fn cost_warning_message_uses_dollars() {
    let mut m = Meter::default();
    m.record_turn(&priced(0, 0, 0.8), None);
    let Status::Warn(notices) = m.check(&cost(1.0)) else {
        panic!("expected a warning")
    };
    assert_eq!(notices[0].message, "budget: cost $0.80/$1.00 (80%)");
    let mut tiny = Meter::default();
    tiny.record_turn(&priced(0, 0, 0.0012), None);
    let Status::Warn(notices) = tiny.check(&cost(0.0015)) else {
        panic!("expected a warning")
    };
    assert_eq!(notices[0].message, "budget: cost $0.0012/$0.0015 (80%)");
}

#[test]
fn several_limits_warn_together_and_the_first_reached_is_exceeded() {
    let limits = Limits {
        max_turns: Some(10),
        max_tokens: Some(100),
        max_cost_usd: Some(1.0),
    };
    let mut m = Meter::default();
    m.record_turn(&priced(85, 0, 0.85), None);
    let Status::Warn(notices) = m.check(&limits) else {
        panic!("expected warnings")
    };
    assert_eq!(notices.len(), 2);
    assert_eq!(notices[0].kind, Kind::Tokens);
    assert_eq!(notices[1].kind, Kind::Cost);

    m.record_turn(&priced(20, 0, 0.1), None);
    let Status::Exceeded(n) = m.check(&limits) else {
        panic!("expected exceeded")
    };
    assert_eq!(n.kind, Kind::Tokens, "turns are fine, tokens are first over");
}

#[test]
fn no_limits_never_warn() {
    let mut m = Meter::default();
    turns_at(&mut m, 500);
    assert_eq!(m.check(&Limits::NONE), Status::Ok);
    assert_eq!(m.take_new_warnings(&Limits::NONE), Vec::new());
}

#[test]
fn each_warning_fires_once_per_kind() {
    let limits = Limits {
        max_turns: Some(10),
        max_tokens: Some(1000),
        ..Limits::NONE
    };
    let mut m = Meter::default();
    turns_at(&mut m, 8);
    let first = m.take_new_warnings(&limits);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].message, "budget: turns 8/10 (80%)");
    assert!(m.take_new_warnings(&limits).is_empty(), "already warned");

    m.record_turn(&usage(800, 0), None);
    let second = m.take_new_warnings(&limits);
    assert_eq!(second.len(), 1, "tokens cross 80% now, turns do not repeat");
    assert_eq!(second[0].kind, Kind::Tokens);
    assert_eq!(m.take_new_warnings(&limits), Vec::new());
}

#[test]
fn exceeded_fires_once_and_is_not_repeated_as_a_warning() {
    let limits = turns(2);
    let mut m = Meter::default();
    turns_at(&mut m, 2);
    let got = m.take_new_warnings(&limits);
    assert_eq!(got.len(), 1, "a jump straight to 100% gives the exceeded notice only");
    assert_eq!(got[0].message, "budget exceeded: turns 2/2, the run is stopped");
    m.record_turn(&usage(1, 0), None);
    assert_eq!(m.take_new_warnings(&limits), Vec::new());
}

#[test]
fn warn_then_exceeded_gives_both_notices() {
    let limits = turns(10);
    let mut m = Meter::default();
    turns_at(&mut m, 8);
    assert_eq!(m.take_new_warnings(&limits).len(), 1);
    turns_at(&mut m, 2);
    let got = m.take_new_warnings(&limits);
    assert_eq!(got.len(), 1);
    assert!(got[0].message.starts_with("budget exceeded"));
    assert_eq!(m.take_new_warnings(&limits), Vec::new());
}
