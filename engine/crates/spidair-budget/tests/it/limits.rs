//! Limits: validation, serde shape, narrowing for child runs.

use spidair_budget::{BudgetError, Limits};

fn lim(turns: Option<u32>, tokens: Option<u64>, cost: Option<f64>) -> Limits {
    Limits {
        max_turns: turns,
        max_tokens: tokens,
        max_cost_usd: cost,
    }
}

#[test]
fn validate_accepts_positive_limits_and_none() {
    assert!(Limits::NONE.validate().is_ok());
    assert!(lim(Some(1), Some(1), Some(0.01)).validate().is_ok());
    assert!(lim(None, None, Some(1e9)).validate().is_ok());
}

#[test]
fn validate_rejects_zero_limits() {
    assert_eq!(
        lim(Some(0), None, None).validate(),
        Err(BudgetError::ZeroLimit("max turns"))
    );
    assert_eq!(
        lim(None, Some(0), None).validate(),
        Err(BudgetError::ZeroLimit("max tokens"))
    );
    assert_eq!(
        lim(None, None, Some(0.0)).validate(),
        Err(BudgetError::ZeroLimit("max cost"))
    );
}

#[test]
fn validate_rejects_nan_infinite_and_negative_cost() {
    for cost in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.5] {
        assert!(
            matches!(lim(None, None, Some(cost)).validate(), Err(BudgetError::InvalidCost(_))),
            "{cost}"
        );
    }
}

#[test]
fn deserialize_uses_camel_case_and_validates() {
    let ok: Limits = serde_json::from_str(r#"{"maxTurns": 10, "maxTokens": 500000, "maxCost": 1.5}"#).unwrap();
    assert_eq!(ok, lim(Some(10), Some(500_000), Some(1.5)));
    let partial: Limits = serde_json::from_str(r#"{"maxCost": 2}"#).unwrap();
    assert_eq!(partial, lim(None, None, Some(2.0)));
    let empty: Limits = serde_json::from_str("{}").unwrap();
    assert_eq!(empty, Limits::NONE);

    for bad in [
        r#"{"maxTurns": 0}"#,
        r#"{"maxTokens": 0}"#,
        r#"{"maxCost": -1}"#,
        r#"{"maxCost": 0}"#,
    ] {
        assert!(serde_json::from_str::<Limits>(bad).is_err(), "{bad}");
    }
}

#[test]
fn serialize_round_trips_with_camel_case_names() {
    let l = lim(Some(3), Some(9), Some(0.25));
    let json = serde_json::to_string(&l).unwrap();
    assert!(
        json.contains("\"maxTurns\":3") && json.contains("\"maxTokens\":9") && json.contains("\"maxCost\":0.25"),
        "{json}"
    );
    assert_eq!(serde_json::from_str::<Limits>(&json).unwrap(), l);
}

#[test]
fn min_with_takes_the_stricter_value_per_field() {
    let child = lim(Some(20), None, Some(5.0));
    let parent = lim(Some(10), Some(1000), Some(2.0));
    assert_eq!(child.min_with(&parent), lim(Some(10), Some(1000), Some(2.0)));
    assert_eq!(parent.min_with(&child), lim(Some(10), Some(1000), Some(2.0)));
    assert_eq!(Limits::NONE.min_with(&Limits::NONE), Limits::NONE);
}

#[test]
fn for_child_never_widens_the_parent() {
    let own = lim(Some(50), Some(100), None);
    let remaining = lim(Some(4), Some(500), Some(0.10));
    let got = Limits::for_child(&own, &remaining);
    assert_eq!(got, lim(Some(4), Some(100), Some(0.10)));
    // A child with no limits of its own gets exactly what the parent has left.
    assert_eq!(Limits::for_child(&Limits::NONE, &remaining), remaining);
}

#[test]
fn deserialize_rejects_unknown_keys() {
    // A misspelt key must not silently mean "no limit".
    assert!(serde_json::from_str::<Limits>(r#"{"maxTurn": 3}"#).is_err());
}
