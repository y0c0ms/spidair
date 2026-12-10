//! CLI value parsers: token counts and dollar amounts.

use spidair_budget::{BudgetError, parse_cost, parse_tokens};

#[test]
fn tokens_accept_plain_and_suffixed_counts() {
    assert_eq!(parse_tokens("1").unwrap(), 1);
    assert_eq!(parse_tokens("500000").unwrap(), 500_000);
    assert_eq!(parse_tokens("500k").unwrap(), 500_000);
    assert_eq!(parse_tokens("500K").unwrap(), 500_000);
    assert_eq!(parse_tokens("2M").unwrap(), 2_000_000);
    assert_eq!(parse_tokens("2m").unwrap(), 2_000_000);
    assert_eq!(parse_tokens("1.5M").unwrap(), 1_500_000);
    assert_eq!(parse_tokens("1.5k").unwrap(), 1_500);
    assert_eq!(parse_tokens("  2M ").unwrap(), 2_000_000);
}

#[test]
fn tokens_reject_bad_values_with_a_reason() {
    for bad in [
        "",
        "k",
        "M",
        "0",
        "0k",
        "-5",
        "1e6",
        "abc",
        "1.2.3",
        "2 M",
        "1.0000001",
        "0.5",
        "inf",
        "1000000000000000000000000k",
    ] {
        let err = parse_tokens(bad).unwrap_err();
        assert!(
            matches!(
                err,
                BudgetError::InvalidValue {
                    what: "token count",
                    ..
                }
            ),
            "{bad:?}: {err}"
        );
        assert!(err.to_string().contains("token count"), "{bad:?}: {err}");
    }
}

#[test]
fn tokens_error_names_the_input_and_the_reason() {
    let msg = parse_tokens("0").unwrap_err().to_string();
    assert_eq!(msg, "invalid token count \"0\": must be greater than 0");
    let msg = parse_tokens("1.5").unwrap_err().to_string();
    assert!(msg.contains("not a whole number"), "{msg}");
}

#[test]
fn cost_accepts_dollars_with_or_without_sign() {
    assert!((parse_cost("1.50").unwrap() - 1.5).abs() < 1e-12);
    assert!((parse_cost("$1.50").unwrap() - 1.5).abs() < 1e-12);
    assert!((parse_cost("$ 2").unwrap() - 2.0).abs() < 1e-12);
    assert!((parse_cost("0.05").unwrap() - 0.05).abs() < 1e-12);
}

#[test]
fn cost_rejects_zero_negative_nan_infinite_and_junk() {
    for bad in [
        "", "$", "0", "$0", "-1", "$-1", "NaN", "nan", "inf", "$inf", "abc", "1,50",
    ] {
        let err = parse_cost(bad).unwrap_err();
        assert!(
            matches!(err, BudgetError::InvalidValue { what: "cost", .. }),
            "{bad:?}: {err}"
        );
    }
    assert!(
        parse_cost("-1")
            .unwrap_err()
            .to_string()
            .contains("must not be negative")
    );
    assert!(parse_cost("inf").unwrap_err().to_string().contains("finite"));
}
