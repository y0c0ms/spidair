//! The voice settings (design section 13) and their validation: VM-01 (start with voice off), VM-16 (wake word off by
//! default), VM-38 (voice `am_michael`), VM-133 (a remote endpoint needs the allow), VM-142 (speed range), VM-143 (both
//! endpoints before voice turns on), and the silence and progress ranges (VM-13, VM-64).

use crate::types::{Speed, SpeedError};
use serde_json::{Map, Value};
use std::net::IpAddr;

/// The word the device settings hold for the system's default device (the Settings choice of the device rows saves it).
pub const SYSTEM_DEVICE: &str = "system default";

/// A device setting: its node name, or None for the system default.
fn device(map: &Map<String, Value>, key: &'static str) -> Result<Option<String>, ConfigError> {
    Ok(text(map, key)?.filter(|name| name != SYSTEM_DEVICE))
}

/// The voice `am_michael` (VM-38).
pub const DEFAULT_VOICE: &str = "am_michael";

/// How the listening mode is chosen (`voice.mode`, VM-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModeSetting {
    /// Open mic when the canceller is healthy, else push to talk (the default).
    #[default]
    Auto,
    /// Open mic; refused unless the canceller is healthy (VM-08).
    OpenMic,
    /// Push to talk.
    PushToTalk,
}

/// The voice settings with their defaults (design section 13).
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per voice.* setting of design section 13"
)]
pub struct VoiceConfig {
    /// `voice.startWithVoice`: voice starts at session start (VM-01).
    pub start_with_voice: bool,
    /// `voice.wakeWord`: "Hey spidair" starts voice (VM-16, VM-17).
    pub wake_word: bool,
    /// `voice.mode`.
    pub mode: ModeSetting,
    /// `voice.inputDevice`; `None` is the system default.
    pub input_device: Option<String>,
    /// `voice.outputDevice`; `None` is the system default.
    pub output_device: Option<String>,
    /// `voice.voice` (VM-38).
    pub voice: String,
    /// `voice.speed` (VM-142).
    pub speed: Speed,
    /// `voice.acknowledge` (VM-30).
    pub acknowledge: bool,
    /// `voice.silenceMs`, 600 to 5000 (VM-13; the operator's pauses were cut at 1200, 2026-12-22).
    pub silence_ms: u32,
    /// `voice.bargeIn` (VM-51).
    pub barge_in: bool,
    /// `voice.bargeInWithoutCanceller`: for headphones. The mic stays open while a reply plays and barge-in is armed
    /// without a passing probe; with speakers the answer interrupts itself.
    pub barge_in_without_canceller: bool,
    /// `voice.ignoreOtherAudio`: what other programs play on the speakers is not taken for the user's words.
    pub ignore_other_audio: bool,
    /// `voice.sttUrl`; `None` until set (VM-143).
    pub stt_url: Option<String>,
    /// `voice.sttModel`: the model name sent with each transcription to `stt_url`; `None` leaves the server's default.
    pub stt_model: Option<String>,
    /// `voice.sttFallbackUrl`: tried once when `stt_url` cannot answer; its requests carry no model.
    pub stt_fallback_url: Option<String>,
    /// `voice.ttsUrl`; `None` until set (VM-143).
    pub tts_url: Option<String>,
    /// `voice.allowRemoteEndpoints` (VM-133).
    pub allow_remote_endpoints: bool,
    /// `voice.debugClips` (VM-110, VM-111).
    pub debug_clips: bool,
    /// `voice.spokenProgressSec`, 10 to 300 (VM-64).
    pub spoken_progress_sec: u32,
    /// `voice.corrections`: what the recogniser always writes wrong and what was meant (`{"Sessing": "sesync"}`).
    pub corrections: Vec<(String, String)>,
    /// `voice.languages`: the codes of the languages the user speaks (`["en", "pt"]`), as a list or one string with
    /// commas. Empty: English only.
    pub languages: Vec<String>,
}

/// A voice setting refused by validation. Each message names the setting (VM-142, VM-133).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ConfigError {
    /// `voice.speed` outside 0.75 to 2.0 (VM-142).
    #[error("{0}")]
    Speed(#[from] SpeedError),
    /// An endpoint that is not local, without `voice.allowRemoteEndpoints` (VM-133).
    #[error("{key} names a remote host; set voice.allowRemoteEndpoints to true to allow it")]
    RemoteEndpoint {
        /// The setting that holds the URL.
        key: &'static str,
    },
    /// A number outside its range.
    #[error("{key} must be between {min} and {max}")]
    OutOfRange {
        /// The setting.
        key: &'static str,
        /// The lowest value.
        min: u32,
        /// The highest value.
        max: u32,
    },
    /// A language that is not named by its code.
    #[error("{key} takes language codes such as en or pt, not \"{code}\"")]
    Language {
        /// The setting.
        key: &'static str,
        /// What stands there.
        code: String,
    },
    /// A setting of the wrong JSON type.
    #[error("{key} has the wrong type")]
    WrongType {
        /// The setting.
        key: &'static str,
    },
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            start_with_voice: false,
            wake_word: false,
            mode: ModeSetting::Auto,
            input_device: None,
            output_device: None,
            voice: DEFAULT_VOICE.to_owned(),
            speed: Speed::default(),
            acknowledge: true,
            silence_ms: 2000,
            barge_in: true,
            barge_in_without_canceller: false,
            ignore_other_audio: true,
            stt_url: None,
            stt_model: None,
            stt_fallback_url: None,
            tts_url: None,
            allow_remote_endpoints: false,
            debug_clips: false,
            spoken_progress_sec: 30,
            corrections: Vec::new(),
            languages: Vec::new(),
        }
    }
}

impl VoiceConfig {
    /// Reads the `voice.*` keys of a settings map; missing keys take their defaults, and the result is validated.
    ///
    /// # Errors
    /// Returns [`ConfigError`] naming the setting that is out of range, of the wrong type, or a remote endpoint
    /// without the allow (VM-133, VM-142).
    pub fn from_map(map: &Map<String, Value>) -> Result<Self, ConfigError> {
        let defaults = Self::default();
        let mode = match text(map, "voice.mode")?.as_deref() {
            None | Some("auto") => ModeSetting::Auto,
            Some("openMic") => ModeSetting::OpenMic,
            Some("pushToTalk") => ModeSetting::PushToTalk,
            Some(_) => return Err(ConfigError::WrongType { key: "voice.mode" }),
        };
        let speed = match number(map, "voice.speed")? {
            Some(value) => Speed::new(value)?,
            None => defaults.speed,
        };
        let config = Self {
            start_with_voice: flag(map, "voice.startWithVoice", defaults.start_with_voice)?,
            wake_word: flag(map, "voice.wakeWord", defaults.wake_word)?,
            mode,
            input_device: device(map, "voice.inputDevice")?,
            output_device: device(map, "voice.outputDevice")?,
            voice: text(map, "voice.voice")?.unwrap_or(defaults.voice),
            speed,
            acknowledge: flag(map, "voice.acknowledge", defaults.acknowledge)?,
            silence_ms: ranged(map, "voice.silenceMs", defaults.silence_ms, 600, 5000)?,
            barge_in: flag(map, "voice.bargeIn", defaults.barge_in)?,
            barge_in_without_canceller: flag(
                map,
                "voice.bargeInWithoutCanceller",
                defaults.barge_in_without_canceller,
            )?,
            ignore_other_audio: flag(map, "voice.ignoreOtherAudio", defaults.ignore_other_audio)?,
            stt_url: text(map, "voice.sttUrl")?,
            stt_model: text(map, "voice.sttModel")?,
            stt_fallback_url: text(map, "voice.sttFallbackUrl")?,
            tts_url: text(map, "voice.ttsUrl")?,
            allow_remote_endpoints: flag(map, "voice.allowRemoteEndpoints", defaults.allow_remote_endpoints)?,
            debug_clips: flag(map, "voice.debugClips", defaults.debug_clips)?,
            spoken_progress_sec: ranged(map, "voice.spokenProgressSec", defaults.spoken_progress_sec, 10, 300)?,
            corrections: corrections(map, "voice.corrections")?,
            languages: languages(map, "voice.languages")?,
        };
        config.validate()?;
        Ok(config)
    }

    /// Checks the remote-endpoint rule on the current values (VM-133). The fallback speech endpoint is checked too.
    ///
    /// # Errors
    /// Returns [`ConfigError::RemoteEndpoint`] for a non-local URL without `allow_remote_endpoints`.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.allow_remote_endpoints {
            return Ok(());
        }
        let remote = [
            ("voice.sttUrl", self.stt_url.as_deref()),
            ("voice.sttFallbackUrl", self.stt_fallback_url.as_deref()),
            ("voice.ttsUrl", self.tts_url.as_deref()),
        ]
        .into_iter()
        .find(|(_, url)| url.is_some_and(|u| !is_local_endpoint(u)));
        match remote {
            Some((key, _)) => Err(ConfigError::RemoteEndpoint { key }),
            None => Ok(()),
        }
    }
}

/// The first endpoint setting with an `https://` address, which the helper cannot use: it has no TLS.
#[must_use]
pub fn https_endpoint(config: &VoiceConfig) -> Option<&'static str> {
    [
        ("voice.sttUrl", &config.stt_url),
        ("voice.sttFallbackUrl", &config.stt_fallback_url),
        ("voice.ttsUrl", &config.tts_url),
    ]
    .into_iter()
    .find(|(_, url)| {
        url.as_deref()
            .and_then(|url| url.trim().get(..8))
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
    })
    .map(|(key, _)| key)
}

/// Whether a URL names this machine: `localhost`, a loopback IP address (127.x, `::1`). A URL with no host is not local.
#[must_use]
pub fn is_local_endpoint(url: &str) -> bool {
    let url = url.trim();
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    if let Ok(ip) = authority.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    let host = match authority.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => authority.rsplit_once(':').map_or(authority, |(host, _)| host),
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    host == "localhost" || host.ends_with(".localhost") || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The endpoint settings that must be set before voice turns on (VM-143).
#[must_use]
pub fn missing_endpoints(config: &VoiceConfig) -> Vec<&'static str> {
    [("voice.sttUrl", &config.stt_url), ("voice.ttsUrl", &config.tts_url)]
        .into_iter()
        .filter(|(_, url)| url.as_deref().is_none_or(|u| u.trim().is_empty()))
        .map(|(key, _)| key)
        .collect()
}

fn flag(map: &Map<String, Value>, key: &'static str, default: bool) -> Result<bool, ConfigError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(ConfigError::WrongType { key }),
    }
}

fn text(map: &Map<String, Value>, key: &'static str) -> Result<Option<String>, ConfigError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.trim().is_empty() => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim().to_owned())),
        Some(_) => Err(ConfigError::WrongType { key }),
    }
}

/// Language codes as the speech server names them in its probabilities (two letters, and whisper's "haw" and "yue"), in
/// lower case: an array of strings, or one string with commas. A name such as "portuguese" would never match a detected
/// "pt", and the recording would be asked again in another language.
fn languages(map: &Map<String, Value>, key: &'static str) -> Result<Vec<String>, ConfigError> {
    let all: Vec<&str> = match map.get(key) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(value)) => value.split(',').collect(),
        Some(Value::Array(values)) => values
            .iter()
            .map(|v| v.as_str().ok_or(ConfigError::WrongType { key }))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(ConfigError::WrongType { key }),
    };
    all.into_iter()
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .map(|code| {
            let code = code.to_lowercase();
            let two_letters = code.len() == 2 && code.bytes().all(|b| b.is_ascii_lowercase());
            if two_letters || code == "haw" || code == "yue" {
                Ok(code)
            } else {
                Err(ConfigError::Language { key, code })
            }
        })
        .collect()
}

/// Pairs of text: an object of strings (`{"heard": "meant"}`). A blank key is left out.
fn corrections(map: &Map<String, Value>, key: &'static str) -> Result<Vec<(String, String)>, ConfigError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Object(pairs)) => pairs
            .iter()
            .filter(|(heard, _)| !heard.trim().is_empty())
            .map(|(heard, meant)| match meant {
                Value::String(meant) => Ok((heard.trim().to_owned(), meant.trim().to_owned())),
                _ => Err(ConfigError::WrongType { key }),
            })
            .collect(),
        Some(_) => Err(ConfigError::WrongType { key }),
    }
}

fn number(map: &Map<String, Value>, key: &'static str) -> Result<Option<f64>, ConfigError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value.as_f64().map(Some).ok_or(ConfigError::WrongType { key }),
        Some(_) => Err(ConfigError::WrongType { key }),
    }
}

fn ranged(map: &Map<String, Value>, key: &'static str, default: u32, min: u32, max: u32) -> Result<u32, ConfigError> {
    let Some(value) = number(map, key)? else {
        return Ok(default);
    };
    let whole = value.fract() == 0.0 && (f64::from(min)..=f64::from(max)).contains(&value);
    if !whole {
        return Err(ConfigError::OutOfRange { key, min, max });
    }
    // The range check above keeps the value inside u32, so the cast cannot truncate.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be a whole number in min..=max"
    )]
    Ok(value as u32)
}
