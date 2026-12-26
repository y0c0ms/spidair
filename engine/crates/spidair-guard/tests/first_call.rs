//! The first redaction of a session must not compile the gitleaks rules that ordinary text does not reach. A separate
//! test binary, so this process starts with no rule compiled. Proof for the first-call stall (guard-leak-hardening).

use spidair_guard::{Redactor, rules_compiled};

/// Log and code text with none of the rule keywords (`key`, `token`, `secret`, `auth`, `password`, ...).
fn ordinary_text(bytes: usize) -> String {
    let line = "2026-11-28 INFO request id=42 path=/v1/messages status=200 bytes=1234 took=12ms ok\n";
    line.repeat(bytes / line.len() + 1)
}

#[test]
fn ordinary_text_compiles_no_gitleaks_rule() {
    let redactor = Redactor::new([]);
    let text = ordinary_text(100_000);
    let out = redactor.redact(&text);
    assert!(matches!(out, std::borrow::Cow::Borrowed(_)), "nothing to hide");
    assert_eq!(
        rules_compiled(),
        0,
        "no rule keyword is in the text, so no rule regex is compiled"
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "timing: debug builds are too slow to time")]
fn first_call_on_ordinary_text_is_fast() {
    let redactor = Redactor::new([]);
    let text = ordinary_text(100_000);
    let start = std::time::Instant::now();
    let _ = redactor.redact(&text);
    let elapsed = start.elapsed();
    // A generous bound: the regressed build spent 1.6 s here in release.
    assert!(elapsed.as_millis() < 100, "first call took {elapsed:?}");
}
