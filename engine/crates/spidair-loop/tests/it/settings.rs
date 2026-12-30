//! The `loop` settings block: omp's `loop.mode` and `loop.conditionTimeoutMs`.

use serde_json::json;
use spidair_loop::settings::{Mode, Settings};

#[test]
fn the_defaults_are_prompt_and_thirty_seconds() {
    let settings = Settings::default();
    assert_eq!(settings.mode, Mode::Prompt);
    assert_eq!(settings.condition_timeout_ms, 30_000);
    assert_eq!(Mode::default(), Mode::Prompt);
}

#[test]
fn both_fields_are_read() {
    let settings = Settings::from_json(&json!({ "mode": "compact", "conditionTimeoutMs": 5_000 }));
    assert_eq!(settings.mode, Mode::Compact);
    assert_eq!(settings.condition_timeout_ms, 5_000);
    let prompting = Settings::from_json(&json!({ "mode": "prompt", "conditionTimeoutMs": 0 }));
    assert_eq!(prompting.mode, Mode::Prompt);
    assert_eq!(prompting.condition_timeout_ms, 0);
}

#[test]
fn a_missing_field_keeps_the_default() {
    assert_eq!(Settings::from_json(&json!({})), Settings::default());
    assert_eq!(
        Settings::from_json(&json!({ "mode": "compact" })).condition_timeout_ms,
        30_000
    );
    assert_eq!(
        Settings::from_json(&json!({ "conditionTimeoutMs": 1_000 })).mode,
        Mode::Prompt
    );
}

#[test]
fn a_malformed_field_keeps_the_default() {
    let malformed = [
        json!({ "mode": "reset", "conditionTimeoutMs": "soon" }),
        json!({ "mode": 7, "conditionTimeoutMs": -1 }),
        json!({ "mode": null, "conditionTimeoutMs": 5_000.5 }),
        json!({ "mode": "Compact" }),
        json!("not an object"),
        json!([1, 2, 3]),
    ];
    for value in malformed {
        assert_eq!(Settings::from_json(&value), Settings::default(), "{value}");
    }
}
