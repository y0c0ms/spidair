//! What of the settings keeps voice from starting, and how it is said.

use super::read_config;

/// Voice said that transcription was down, as if the service had failed.
#[test]
fn an_https_address_is_refused_with_its_reason_when_voice_starts() {
    let dir = tempfile::tempdir().unwrap();
    let start = |stt: &str, tts: &str| {
        let voice = serde_json::json!({"voice": {"sttUrl": stt, "ttsUrl": tts, "allowRemoteEndpoints": true}});
        std::fs::write(dir.path().join("settings.json"), voice.to_string()).unwrap();
        read_config(dir.path()).map(|config| config.tts_url)
    };
    let plain = "http://tts.example.com:8880";
    assert_eq!(start("http://127.0.0.1:9000/v1", plain), Ok(Some(plain.to_owned())));
    assert_eq!(
        start("http://127.0.0.1:9000", "HTTPS://tts.example.com"),
        Err("voice.ttsUrl: no https:// yet, use http://".to_owned())
    );
    assert!(start("https://stt.example.com", plain).is_err_and(|e| e.starts_with("voice.sttUrl")));
}
