//! Learned secret values (`learned.rs`). Each case that ports a secret-guard test says so in its comment; cases
//! marked "new" have no Node counterpart. Every value here is fake and built at run time.

use spidair_guard::learned::LearnedSecrets;
use spidair_guard::redact::secret_spans;

const LATER: &str = "FAKE_LATER_KEY_0002";
const OMNI: &str = "FAKE_OMNI_KEY_0001";
const PASS: &str = "FAKE_DB_PASS_0002";

/// A GitHub-shaped token (`ghp_` plus 36 alphanumerics), built so no token shape sits in the source.
fn gh_token() -> String {
    format!("ghp_{}", "a1".repeat(18))
}

// ports secret-guard/registry.test.ts: 'env: secret-named variables of 8+ characters are registered, others and short ones are not'
#[test]
fn short_values_are_not_learned() {
    let mut s = LearnedSecrets::new([]);
    assert!(!s.learn("SHORT_KEY", "abc123"), "six characters");
    assert!(!s.learn("SEVEN_KEY", "abc1234"), "seven characters");
    assert_eq!(s.redact("abc123 abc1234"), "abc123 abc1234");
    assert!(s.learn("EIGHT_KEY", "abc12345"), "eight characters are learned");
    assert_eq!(s.redact("x abc12345"), "x [REDACTED:EIGHT_KEY]");
}

// ports secret-guard/registry.test.ts: 'dedupe keeps the first name for a value'
#[test]
fn a_value_keeps_its_first_name() {
    let mut s = LearnedSecrets::new([]);
    assert!(s.learn("OMNIROUTE_API_KEY", OMNI));
    assert!(!s.learn("from-file", OMNI), "same value again is not new");
    assert_eq!(s.redact(OMNI), "[REDACTED:OMNIROUTE_API_KEY]");
}

// ports secret-guard/index.test.ts: 'D1: new content is still redacted after a value is learned mid-session'
#[test]
fn a_value_learned_mid_session_redacts_new_text() {
    let mut s = LearnedSecrets::new([]);
    let before = format!("earlier text with {LATER}");
    assert_eq!(s.redact(&before), before, "not known yet");
    assert!(s.learn("LATER_API_KEY", LATER));
    assert_eq!(
        s.redact(&format!("I pasted {LATER} by mistake")),
        "I pasted [REDACTED:LATER_API_KEY] by mistake"
    );
    assert_eq!(
        s.redact(LATER),
        "[REDACTED:LATER_API_KEY]",
        "a new message with the same text is new content"
    );
}

// ports secret-guard/registry.test.ts: 'scanner: finds and redacts every known value in one pass, longest first, names only in hits'
#[test]
fn longest_known_value_wins() {
    let mut s = LearnedSecrets::new([]);
    assert!(s.learn("short-one", "FAKE-ABCDEFGH"));
    assert!(s.learn("long-one", "FAKE-ABCDEFGH-LONGER"));
    assert!(s.learn("other", PASS));
    assert_eq!(
        s.redact(&format!("a FAKE-ABCDEFGH-LONGER b {PASS} c FAKE-ABCDEFGH d")),
        "a [REDACTED:long-one] b [REDACTED:other] c [REDACTED:short-one] d"
    );
}

// ports secret-guard/registry.test.ts: 'scanner: regex characters in values are literal'
#[test]
fn regex_characters_in_a_value_are_literal() {
    let mut s = LearnedSecrets::new([]);
    assert!(s.learn("dots", "FAKE.KEY+(x)"));
    assert_eq!(s.redact("FAKEXKEY+(x)"), "FAKEXKEY+(x)");
    assert_eq!(s.redact("FAKE.KEY+(x)"), "[REDACTED:dots]");
}

// ports secret-guard/registry.test.ts: 'registry: clear drops every value'
#[test]
fn clear_drops_every_value_static_and_learned() {
    let mut s = LearnedSecrets::new([("OMNIROUTE_API_KEY".to_owned(), OMNI.to_owned())]);
    assert!(s.learn("LATER_API_KEY", LATER));
    assert_eq!(s.redact(OMNI), "[REDACTED:OMNIROUTE_API_KEY]");
    s.clear();
    assert_eq!(s.redact(OMNI), OMNI);
    assert_eq!(s.redact(LATER), LATER);
    assert!(
        s.learn("LATER_API_KEY", LATER),
        "a value can be learned again after clear"
    );
}

// new: the static values given to `new` are known from the start, with the same short-value rule.
#[test]
fn static_values_are_known_from_the_start() {
    let s = LearnedSecrets::new([
        ("OMNIROUTE_API_KEY".to_owned(), OMNI.to_owned()),
        ("SHORT".to_owned(), "abc".to_owned()),
    ]);
    assert_eq!(s.redact(&format!("{OMNI} abc")), "[REDACTED:OMNIROUTE_API_KEY] abc");
}

// new: a credential shape in text is learned, so the same value later is redacted by its name, not only by shape.
#[test]
fn a_shape_hit_is_learned_from_text() {
    let token = gh_token();
    let mut s = LearnedSecrets::new([]);
    assert_eq!(s.learn_from_text(&format!("log: {token}")), 1);
    assert_eq!(
        s.redact(&format!("again {token}")),
        "again [REDACTED:github-token-pattern]"
    );
    assert_eq!(
        s.learn_from_text(&format!("log: {token}")),
        0,
        "already known: nothing new"
    );
}

// new: a value after a secret field key is learned from text and then redacted wherever it appears.
#[test]
fn a_field_value_is_learned_from_text() {
    let mut s = LearnedSecrets::new([]);
    let value = "hunter2-fake-value";
    assert_eq!(s.learn_from_text(&format!("config password={value}")), 1);
    assert_eq!(
        s.redact(&format!("bare {value}")),
        "bare [REDACTED:Generic Password Field]"
    );
    assert_eq!(
        s.redact(&format!("password={value}")),
        "password=[REDACTED:Generic Password Field]"
    );
}

// new: a marker that is already in the text is not a secret, so it is not learned.
#[test]
fn markers_are_not_learned() {
    let mut s = LearnedSecrets::new([]);
    assert_eq!(s.learn_from_text("token=[REDACTED:Generic Password Field]"), 0);
    assert_eq!(
        secret_spans("token=[REDACTED:Generic Password Field]"),
        Vec::<(&str, &str)>::new()
    );
    assert_eq!(s.learn_from_text("plain text with no secret in it"), 0);
}
