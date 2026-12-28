//! `/loop`'s argument grammar: omp's examples, and every error message with the usage line where it belongs.

// The helpers panic on misuse, which is how a test fails.
#![expect(clippy::expect_used, reason = "test helpers fail the test on misuse")]

use spidair_loop::condition::Condition;
use spidair_loop::limit::Limit;
use spidair_loop::parse::{LoopArgs, USAGE, parse};

/// A condition of `command` with the given polarity.
fn condition(command: &str, until: bool) -> Condition {
    Condition {
        command: command.to_owned(),
        until,
    }
}

/// The error text `parse` gives for `line`.
fn error(line: &str) -> String {
    match parse(line) {
        Ok(args) => panic!("expected an error for {line:?}, got {args:?}"),
        Err(message) => message,
    }
}

/// The loop arguments as `(limit, condition, prompt)`.
fn three(args: &str) -> (Option<Limit>, Option<Condition>, Option<String>) {
    let LoopArgs {
        limit,
        condition,
        prompt,
    } = parse(args).expect("a valid argument line");
    (limit, condition, prompt)
}

#[test]
fn an_empty_argument_asks_for_nothing() {
    assert_eq!(parse("").expect("valid"), LoopArgs::default());
    assert_eq!(parse("   \n\t ").expect("valid"), LoopArgs::default());
}

#[test]
fn a_bare_count_is_an_iteration_limit() {
    assert_eq!(three("10"), (Some(Limit::Iterations(10)), None, None));
    assert_eq!(three(" 7 "), (Some(Limit::Iterations(7)), None, None));
}

#[test]
fn durations_parse_in_every_unit() {
    assert_eq!(three("10m"), (Some(Limit::Duration { ms: 600_000 }), None, None));
    assert_eq!(three("10min"), (Some(Limit::Duration { ms: 600_000 }), None, None));
    assert_eq!(three("45s"), (Some(Limit::Duration { ms: 45_000 }), None, None));
    assert_eq!(three("2h"), (Some(Limit::Duration { ms: 7_200_000 }), None, None));
    assert_eq!(three("1h30m"), (Some(Limit::Duration { ms: 5_400_000 }), None, None));
    assert_eq!(three("2h30min"), (Some(Limit::Duration { ms: 9_000_000 }), None, None));
}

#[test]
fn a_space_separated_unit_wins_over_a_bare_count() {
    assert_eq!(three("10 minutes"), (Some(Limit::Duration { ms: 600_000 }), None, None));
    assert_eq!(
        three("10 minutes keep going"),
        (
            Some(Limit::Duration { ms: 600_000 }),
            None,
            Some("keep going".to_owned())
        )
    );
    assert_eq!(
        three("5 30s"),
        (Some(Limit::Iterations(5)), None, Some("30s".to_owned()))
    );
}

#[test]
fn text_after_a_limit_is_the_inline_prompt() {
    assert_eq!(
        three("10m keep refactoring"),
        (
            Some(Limit::Duration { ms: 600_000 }),
            None,
            Some("keep refactoring".to_owned())
        )
    );
    assert_eq!(
        three("5 fix the bug"),
        (Some(Limit::Iterations(5)), None, Some("fix the bug".to_owned()))
    );
}

#[test]
fn prose_without_a_limit_is_the_prompt() {
    assert_eq!(three("keep going"), (None, None, Some("keep going".to_owned())));
    assert_eq!(
        three("keep going --until it works"),
        (None, None, Some("keep going --until it works".to_owned()))
    );
}

#[test]
fn a_limit_a_flag_and_a_prompt_compose() {
    assert_eq!(
        three("20 --until 'cargo test' fix the failing tests"),
        (
            Some(Limit::Iterations(20)),
            Some(condition("cargo test", true)),
            Some("fix the failing tests".to_owned())
        )
    );
    assert_eq!(
        three("--while 'test -f x' keep going"),
        (None, Some(condition("test -f x", false)), Some("keep going".to_owned()))
    );
}

#[test]
fn a_flag_value_may_be_quoted_bare_or_after_an_equals_sign() {
    assert_eq!(
        three("--until='cargo test'"),
        (None, Some(condition("cargo test", true)), None)
    );
    assert_eq!(
        three("--until \"cargo test\""),
        (None, Some(condition("cargo test", true)), None)
    );
    assert_eq!(
        three("--until true keep going"),
        (None, Some(condition("true", true)), Some("keep going".to_owned()))
    );
    assert_eq!(
        three("10 minutes --until \"a  b\" go"),
        (
            Some(Limit::Duration { ms: 600_000 }),
            Some(condition("a  b", true)),
            Some("go".to_owned())
        )
    );
}

#[test]
fn a_quoted_command_keeps_escaped_and_multiline_text() {
    assert_eq!(
        three("--until \"node -e \\\"process.exit(0)\\\"\" fix it"),
        (
            None,
            Some(condition("node -e \"process.exit(0)\"", true)),
            Some("fix it".to_owned())
        )
    );
    assert_eq!(
        three("--until 'cargo test'\nfix the tests"),
        (
            None,
            Some(condition("cargo test", true)),
            Some("fix the tests".to_owned())
        )
    );
    assert_eq!(three("--until '--foo'"), (None, Some(condition("--foo", true)), None));
}

#[test]
fn a_zero_count_is_refused() {
    assert_eq!(error("0"), "Loop count must be a positive integer.");
    assert_eq!(error("0 fix it"), "Loop count must be a positive integer.");
    assert_eq!(error("99999999999"), "Loop count must be a positive integer.");
}

#[test]
fn a_signed_limit_token_gets_the_usage_line() {
    assert_eq!(error("-1"), USAGE);
    assert_eq!(error("+5"), USAGE);
    assert_eq!(error("-1 fix it"), USAGE);
}

#[test]
fn other_limit_shaped_tokens_get_the_usage_line() {
    assert_eq!(error("1.5h"), USAGE);
    assert_eq!(error("10x10"), USAGE);
}

#[test]
fn a_zero_duration_is_refused() {
    assert_eq!(error("0s"), "Loop duration must be positive.");
    assert_eq!(error("0m"), "Loop duration must be positive.");
}

#[test]
fn an_unknown_unit_is_refused() {
    assert_eq!(
        error("10fortnights"),
        "Loop duration unit must be seconds, minutes, or hours."
    );
    assert_eq!(error("1h30w"), "Loop duration unit must be seconds, minutes, or hours.");
}

#[test]
fn an_unknown_flag_is_refused_with_the_usage_line() {
    assert_eq!(
        error("--untl 'cargo test'"),
        format!("Unknown /loop flag --untl. {USAGE}")
    );
    assert_eq!(
        error("--until-ish 'cargo test'"),
        format!("Unknown /loop flag --until-ish. {USAGE}")
    );
    assert_eq!(
        error("--until123 fix"),
        format!("Unknown /loop flag --until123. {USAGE}")
    );
    assert_eq!(
        error("--until, keep going"),
        format!("Unknown /loop flag --until,. {USAGE}")
    );
}

#[test]
fn only_one_condition_flag_is_allowed() {
    assert_eq!(error("--until 'a' --while 'b'"), "Use only one of --while or --until.");
}

#[test]
fn a_flag_without_a_command_is_refused() {
    let expected = "--until needs a shell command. Quote it when it contains spaces: /loop --until 'cargo test'.";
    assert_eq!(error("--until"), expected);
    assert_eq!(error("--until ''"), expected);
    assert_eq!(error("--until --while 'cargo test'"), expected);
    assert_eq!(error("--until -f GO keep going"), expected);
}

#[test]
fn an_unterminated_quote_is_refused() {
    assert_eq!(error("--until 'cargo test"), "--until has an unterminated quote.");
    assert_eq!(error("--while \"test -f x"), "--while has an unterminated quote.");
}

#[test]
fn the_usage_line_offers_both_spellings() {
    assert!(USAGE.starts_with("Usage: /loop [count|duration] [--while|--until '<command>'] [prompt]."));
    assert!(USAGE.contains("/loop 10, /loop 10m, /loop 20 --until 'cargo test'"));
}
