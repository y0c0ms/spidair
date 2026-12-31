//! Proof tests for the voice core types and settings (design `docs/engine/design/voice-mode.md`, spec
//! `docs/engine/specs/voice-mode/spec.md`): speed bounds (VM-142, F22), remote endpoints (VM-133), endpoints before
//! voice (VM-143), wake word off by default (VM-16), mode selection (VM-07, VM-08, VM-154).

use proptest::prelude::*;
use serde_json::{Map, Value, json};
use spidair_voice::{
    AecState, ConfigError, Mode, ModeError, ModeSetting, Speed, VoiceConfig, is_local_endpoint, missing_endpoints,
    resolve_mode, select_mode,
};

fn map(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

#[test]
fn vm142_speed_three_is_refused_naming_voice_speed() {
    let err = VoiceConfig::from_map(&map(&json!({"voice.speed": 3}))).expect_err("speed 3 must be refused");
    assert!(err.to_string().contains("voice.speed"), "message was: {err}");
}

#[test]
fn vm142_speed_bounds_are_accepted() {
    assert!(Speed::new(0.75).is_ok(), "0.75 is the lowest speed");
    assert!(Speed::new(2.0).is_ok(), "2.0 is the highest speed");
    let config = VoiceConfig::from_map(&map(&json!({"voice.speed": 2.0}))).expect("2.0 accepted");
    assert!((config.speed.get() - 2.0).abs() < f64::EPSILON);
    assert!(
        Speed::new(0.74).is_err() && Speed::new(2.01).is_err(),
        "just outside the bounds is refused"
    );
}

#[test]
fn vm142_speed_default_is_one() {
    let config = VoiceConfig::default();
    assert!((config.speed.get() - 1.0).abs() < f64::EPSILON);
}

proptest! {
    #[test]
    fn speed_validation_never_accepts_outside_the_range(
        value in prop_oneof![proptest::num::f64::ANY, -1.0..5.0_f64],
    ) {
        let accepted = Speed::new(value).is_ok();
        prop_assert_eq!(accepted, (0.75..=2.0).contains(&value));
    }

    #[test]
    fn speed_clamp_output_is_always_accepted(value in proptest::num::f64::ANY) {
        let clamped = Speed::clamp(value);
        prop_assert!(Speed::new(clamped.get()).is_ok());
    }
}

#[test]
fn vm133_public_host_is_refused_naming_the_allow_setting() {
    let err = VoiceConfig::from_map(&map(
        &json!({"voice.ttsUrl": "https://tts.example.com/v1/audio/speech"}),
    ))
    .expect_err("a public host must be refused");
    assert!(
        err.to_string().contains("voice.allowRemoteEndpoints"),
        "message was: {err}"
    );
    assert!(matches!(err, ConfigError::RemoteEndpoint { key: "voice.ttsUrl" }));
}

#[test]
fn vm133_localhost_is_accepted() {
    for url in [
        "http://localhost:8880/v1/audio/speech",
        "http://127.0.0.1:8880/v1",
        "http://[::1]:8880/v1",
    ] {
        assert!(is_local_endpoint(url), "{url} is local");
        VoiceConfig::from_map(&map(&json!({"voice.ttsUrl": url}))).expect("a local endpoint is accepted");
    }
}

#[test]
fn vm133_public_host_is_allowed_only_with_the_allow() {
    let config = map(&json!({"voice.ttsUrl": "https://tts.example.com/v1", "voice.allowRemoteEndpoints": true}));
    VoiceConfig::from_map(&config).expect("the allow lets a remote endpoint through");
    let without = map(&json!({"voice.ttsUrl": "https://tts.example.com/v1", "voice.allowRemoteEndpoints": false}));
    VoiceConfig::from_map(&without).expect_err("without the allow it is refused");
}

#[test]
fn stt_model_and_fallback_url_are_read_and_default_to_none() {
    let defaults = VoiceConfig::from_map(&map(&json!({}))).expect("empty settings are valid");
    assert_eq!(defaults.stt_model, None, "no model unless voice.sttModel is set");
    assert_eq!(
        defaults.stt_fallback_url, None,
        "no fallback unless voice.sttFallbackUrl is set"
    );
    let set = VoiceConfig::from_map(&map(&json!({
        "voice.sttUrl": "http://127.0.0.1:11435",
        "voice.sttModel": " whisper-gpu ",
        "voice.sttFallbackUrl": "http://127.0.0.1:11436",
    })))
    .expect("local speech endpoints are accepted");
    assert_eq!(
        set.stt_model.as_deref(),
        Some("whisper-gpu"),
        "the model is trimmed like the other text settings"
    );
    assert_eq!(set.stt_fallback_url.as_deref(), Some("http://127.0.0.1:11436"));
    let blank = VoiceConfig::from_map(&map(&json!({"voice.sttModel": "  "}))).expect("a blank model is no model");
    assert_eq!(blank.stt_model, None);
}

#[test]
fn stt_fallback_url_wrong_type_is_named() {
    let err = VoiceConfig::from_map(&map(&json!({"voice.sttFallbackUrl": 11436}))).expect_err("a number is not a URL");
    assert!(err.to_string().contains("voice.sttFallbackUrl"), "message was: {err}");
}

#[test]
fn stt_fallback_remote_host_needs_the_allow_like_the_main_url() {
    let remote = map(&json!({"voice.sttFallbackUrl": "https://stt.example.com/v1"}));
    let err = VoiceConfig::from_map(&remote).expect_err("a remote fallback needs the allow");
    assert!(
        matches!(
            err,
            ConfigError::RemoteEndpoint {
                key: "voice.sttFallbackUrl"
            }
        ),
        "the refusal names the fallback: {err}"
    );
    let allowed =
        map(&json!({"voice.sttFallbackUrl": "https://stt.example.com/v1", "voice.allowRemoteEndpoints": true}));
    VoiceConfig::from_map(&allowed).expect("the allow lets the remote fallback through");
}

#[test]
fn the_corrections_and_the_languages_are_read_from_the_settings() {
    assert_eq!(VoiceConfig::default().corrections, []);
    let listed =
        VoiceConfig::from_map(&map(&json!({"voice.corrections": {"Sessing": "sesync", " ": "x"}}))).expect("an object");
    assert_eq!(listed.corrections, [("Sessing".to_owned(), "sesync".to_owned())]);
    let spoken = VoiceConfig::from_map(&map(&json!({"voice.languages": ["EN", " pt ", ""]}))).expect("a list");
    assert_eq!(spoken.languages, ["en", "pt"]);
    assert!(VoiceConfig::default().languages.is_empty(), "English only, as before");
    let commas = VoiceConfig::from_map(&map(&json!({"voice.languages": "en, pt,"}))).expect("one string");
    assert_eq!(commas.languages, ["en", "pt"]);
    for wrong in [
        json!({"voice.languages": 3}),
        json!({"voice.languages": [3]}),
        json!({"voice.corrections": ["a"]}),
        json!({"voice.corrections": {"a": 1}}),
    ] {
        let err = VoiceConfig::from_map(&map(&wrong)).expect_err("the wrong type is refused");
        assert!(
            err.to_string().starts_with("voice.languages") || err.to_string().starts_with("voice.corrections"),
            "{err}"
        );
    }
}

/// Review of 3e2540f96: `["english", "portuguese"]` was taken as it stood, and detected Portuguese was then asked again as
/// English and came back translated.
#[test]
fn a_language_that_is_not_a_code_is_refused() {
    for wrong in [
        json!({"voice.languages": ["english", "portuguese"]}),
        json!({"voice.languages": "en, auto"}),
        json!({"voice.languages": ["en", "p1"]}),
    ] {
        let err = VoiceConfig::from_map(&map(&wrong)).expect_err("not a language code");
        assert!(err.to_string().starts_with("voice.languages"), "{err}");
    }
    let codes = VoiceConfig::from_map(&map(&json!({"voice.languages": ["yue", "haw", "PT"]}))).expect("codes");
    assert_eq!(codes.languages, ["yue", "haw", "pt"]);
}

#[test]
fn other_audio_is_ignored_unless_the_setting_says_no() {
    assert!(VoiceConfig::default().ignore_other_audio);
    let off = VoiceConfig::from_map(&map(&json!({"voice.ignoreOtherAudio": false}))).expect("a flag");
    assert!(!off.ignore_other_audio);
}

#[test]
fn barge_in_without_canceller_is_off_by_default_and_read_as_a_flag() {
    assert!(!VoiceConfig::default().barge_in_without_canceller);
    let on = VoiceConfig::from_map(&map(&json!({"voice.bargeInWithoutCanceller": true}))).expect("a flag");
    assert!(on.barge_in_without_canceller);
    let err = VoiceConfig::from_map(&map(&json!({"voice.bargeInWithoutCanceller": "yes"})))
        .expect_err("a string is not a flag");
    assert!(
        err.to_string().contains("voice.bargeInWithoutCanceller"),
        "message was: {err}"
    );
}

#[test]
fn vm143_missing_endpoints_are_named() {
    let config = VoiceConfig::default();
    assert_eq!(missing_endpoints(&config), vec!["voice.sttUrl", "voice.ttsUrl"]);
    let with_tts = VoiceConfig::from_map(&map(&json!({"voice.ttsUrl": "http://localhost:8880"}))).expect("valid");
    assert_eq!(missing_endpoints(&with_tts), vec!["voice.sttUrl"]);
}

#[test]
fn vm16_wake_word_is_off_by_default() {
    assert!(!VoiceConfig::default().wake_word);
    assert!(
        !VoiceConfig::from_map(&map(&json!({})))
            .expect("empty settings are valid")
            .wake_word
    );
}

#[test]
fn vm07_vm08_vm154_canceller_ok_is_open_mic() {
    assert_eq!(select_mode(AecState::Ok), Mode::OpenMic);
}

#[test]
fn vm07_vm08_vm154_missing_or_failed_canceller_is_push_to_talk() {
    assert_eq!(select_mode(AecState::Missing), Mode::PushToTalk);
    assert_eq!(select_mode(AecState::Failed), Mode::PushToTalk);
}

#[test]
fn vm08_open_mic_setting_is_refused_without_a_healthy_canceller() {
    assert_eq!(resolve_mode(ModeSetting::OpenMic, AecState::Ok), Ok(Mode::OpenMic));
    assert_eq!(
        resolve_mode(ModeSetting::OpenMic, AecState::Failed),
        Err(ModeError::OpenMicNeedsCanceller(AecState::Failed))
    );
    assert_eq!(resolve_mode(ModeSetting::Auto, AecState::Missing), Ok(Mode::PushToTalk));
}

/// The helper has no TLS: the setting to change is named.
#[test]
fn an_https_endpoint_is_named_by_its_setting() {
    let named = |settings: &Value| {
        let config = VoiceConfig::from_map(&map(settings)).expect("a valid configuration");
        spidair_voice::config::https_endpoint(&config)
    };
    let http = "http://127.0.0.1:9000";
    assert_eq!(named(&json!({"voice.sttUrl": http, "voice.ttsUrl": http})), None);
    assert_eq!(named(&json!({})), None);
    for key in ["voice.sttUrl", "voice.sttFallbackUrl", "voice.ttsUrl"] {
        for url in ["https://localhost:9000", " HTTPS://localhost"] {
            assert_eq!(named(&json!({key: url})), Some(key), "{url}");
        }
    }
}
