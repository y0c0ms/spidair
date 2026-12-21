//! The TTS request and the runtime sanity check (design 6.2; VM-37, VM-38, VM-43; F3).

use crate::types::{Pcm, Speed};

/// The default voice (VM-38, operator's choice D6).
pub const DEFAULT_VOICE: &str = "am_michael";
/// Speed bounds (VM-37, F22).
pub const SPEED_MIN: f32 = 0.75;
/// Speed bounds (VM-37, F22).
pub const SPEED_MAX: f32 = 2.0;
/// The step of the spoken "faster" and "slower".
pub const SPEED_STEP: f32 = 0.25;
/// Sample rate of the service's PCM s16 (Kokoro, 24 kHz).
pub const SAMPLE_RATE: u32 = 24_000;
/// Duration bounds per character (VM-43).
pub const MIN_SECONDS_PER_CHAR: f64 = 0.04;
/// Duration bounds per character (VM-43).
pub const MAX_SECONDS_PER_CHAR: f64 = 0.12;
/// The notice shown when a sentence is not played (VM-43).
pub const NOT_SPOKEN: &str = "not spoken: voice check failed";

/// The voice to request: the setting, or `am_michael` when none is set (VM-38).
#[must_use]
pub fn voice_for(setting: Option<&str>) -> &str {
    setting
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(DEFAULT_VOICE)
}

/// The speed clamped to the bounds; a NaN is 1.0.
#[must_use]
pub fn clamp_speed(speed: f32) -> f32 {
    if speed.is_nan() {
        return 1.0;
    }
    speed.clamp(SPEED_MIN, SPEED_MAX)
}

/// The request body of one sentence: `input`, `voice`, `speed` (6.2).
#[must_use]
pub fn request_body(text: &str, voice: &str, speed: f32) -> serde_json::Value {
    serde_json::json!({ "input": text, "voice": voice, "speed": clamp_speed(speed) })
}

/// Whether a sentence's audio duration is in bounds for its characters (VM-43).
#[must_use]
pub fn duration_ok(chars: usize, samples: usize, rate: u32) -> bool {
    if chars == 0 || rate == 0 {
        return false;
    }
    let seconds = as_f64(samples) / f64::from(rate);
    let per_char = seconds / as_f64(chars);
    (MIN_SECONDS_PER_CHAR..=MAX_SECONDS_PER_CHAR).contains(&per_char)
}

fn as_f64(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}

/// The verdict for one synthesised sentence: `Ok(())` to play, or the notice text.
///
/// # Errors
/// The notice text ([`NOT_SPOKEN`]) when the audio must not be played.
pub fn check_audio(text: &str, audio: Result<usize, &str>) -> Result<(), &'static str> {
    match audio {
        Ok(samples) if duration_ok(text.chars().count(), samples, SAMPLE_RATE) => Ok(()),
        _ => Err(NOT_SPOKEN),
    }
}

/// The speaker's speed: a change applies from the next request (VM-37).
#[derive(Debug)]
pub struct Speaker {
    speed: f32,
}

impl Speaker {
    /// A speaker at speed 1.0.
    #[must_use]
    pub fn new() -> Self {
        Self { speed: 1.0 }
    }

    /// The speed the next request uses.
    #[must_use]
    pub fn speed(&self) -> f32 {
        self.speed
    }

    /// Sets the speed (clamped); requests already sent keep theirs.
    pub fn set_speed(&mut self, speed: f32) {
        self.speed = clamp_speed(speed);
    }

    /// The request body for the next sentence at the current speed.
    #[must_use]
    pub fn request(&self, text: &str, voice: &str) -> serde_json::Value {
        request_body(text, voice, self.speed)
    }
}

impl Default for Speaker {
    fn default() -> Self {
        Self::new()
    }
}

/// One spoken step of the speed: up by [`SPEED_STEP`] or down, within the bounds (VM-37).
#[must_use]
pub fn stepped(speed: f32, up: bool) -> f32 {
    clamp_speed(if up { speed + SPEED_STEP } else { speed - SPEED_STEP })
}

/// A synthesis failure. Carries no text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TtsError {
    /// The service refused or did not answer.
    #[error("the speech service did not answer")]
    Unavailable,
    /// The service answered with an error status.
    #[error("the speech service refused the sentence (status {0})")]
    Refused(u16),
}

/// Synthesises one sentence (`POST /v1/audio/speech`, design 6.2).
pub trait TtsClient {
    /// Synthesises `text` in `voice` at `speed`.
    ///
    /// # Errors
    /// Returns [`TtsError`] when the service fails.
    fn synth(&self, text: &str, voice: &str, speed: Speed) -> Result<Pcm, TtsError>;
}
