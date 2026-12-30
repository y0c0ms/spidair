//! The TTS request and the runtime sanity check (design 6.2; VM-37, VM-38, VM-43; F3).

use std::time::Duration;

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
/// The fixed allowance on the upper duration bound, for the padding the service adds to a short sentence.
pub const MAX_PADDING_SECONDS: f64 = 1.5;
/// The characters a second [`DEFAULT_VOICE`] says at speed 1.0 (787 characters in 50.6 s, measured 2026-12-28).
pub const CHARS_PER_SECOND: f64 = 15.5;
/// A reply is read out for this long at the most (operator, 2026-12-28: no limit but for a reply that runs away): then the
/// sentence is finished and the rest stays on screen (VM-35).
pub const LONGEST_SECONDS: f64 = 600.0;
/// A sentence that goes on for this long after [`LONGEST_SECONDS`] is not waited for.
pub const FINISH_SECONDS: f64 = 30.0;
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
    duration_ok_at(chars, samples, rate, 1.0)
}

/// [`duration_ok`] for audio synthesised at `speed`: the bounds are for normal speed, so the duration is scaled back to
/// 1x first (1.5x audio is two thirds as long and must not be refused as too short).
#[must_use]
pub fn duration_ok_at(chars: usize, samples: usize, rate: u32, speed: f64) -> bool {
    if chars == 0 || rate == 0 {
        return false;
    }
    let speed = if speed.is_finite() && speed > 0.0 { speed } else { 1.0 };
    let seconds = as_f64(samples) / f64::from(rate) * speed;
    // A short sentence ("Ok.", "Done.") comes with the service's own padding, a second or so of audio for three characters:
    // the upper bound carries a fixed allowance, or every short reply would be refused as not spoken.
    seconds >= as_f64(chars) * MIN_SECONDS_PER_CHAR
        && seconds <= as_f64(chars) * MAX_SECONDS_PER_CHAR + MAX_PADDING_SECONDS
}

fn as_f64(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap_or(u32::MAX))
}

/// How fast the voice in use speaks: [`CHARS_PER_SECOND`] to begin with, and more and more what its sentences took.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pace {
    chars: f64,
    /// The seconds they took, at speed 1.0.
    seconds: f64,
}

impl Pace {
    /// What the measured pace counts for against the sentences heard: as much as this many seconds of them.
    const TRUST_SECONDS: f64 = 30.0;

    /// A sentence of `chars` characters took `ms` milliseconds at `speed`.
    pub fn heard(&mut self, chars: usize, ms: u64, speed: f64) {
        self.chars += as_f64(chars);
        self.seconds += Duration::from_millis(ms).as_secs_f64() * speed;
    }

    /// How many seconds `chars` characters take at `speed`.
    #[must_use]
    pub fn seconds(&self, chars: usize, speed: f64) -> f64 {
        as_f64(chars) * self.seconds / self.chars / speed
    }
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            chars: CHARS_PER_SECOND * Self::TRUST_SECONDS,
            seconds: Self::TRUST_SECONDS,
        }
    }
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

#[cfg(test)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "test: a few seconds of samples at a fixed rate, positive and far below usize"
)]
mod speed_tests {
    use super::*;

    #[test]
    fn a_short_reply_with_the_services_padding_is_spoken() {
        let rate = SAMPLE_RATE;
        let samples = |secs: f64| (secs * f64::from(rate)) as usize;
        for (text, secs) in [("Ok.", 0.97), ("Yes.", 1.0), ("Done.", 1.1), ("Sure thing.", 1.15)] {
            assert!(duration_ok(text.chars().count(), samples(secs), rate), "{text}");
        }
        assert!(
            !duration_ok(3, samples(6.0), rate),
            "a runaway for three characters is still refused"
        );
        assert!(!duration_ok(60, samples(0.5), rate), "too short is still refused");
    }

    #[test]
    fn the_pace_is_the_measured_one_and_follows_what_is_heard() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let mut pace = Pace::default();
        assert!(close(pace.seconds(155, 1.0), 10.0), "{pace:?}");
        assert!(close(pace.seconds(155, 2.0), 5.0));
        // As much again of a voice that says 7.75 characters a second: 60 s for its 465 at speed 1.0.
        pace.heard(465, 30_000, 2.0);
        assert!(close(pace.seconds(930, 1.0), 90.0), "{pace:?}");
        assert!(close(pace.seconds(930, 0.5), 180.0));
    }

    #[test]
    fn audio_synthesised_faster_is_judged_at_its_speed() {
        // 60 chars at 0.06 s/char at 1x = 3.6 s; at 1.5x the service returns 2.4 s (0.04 s/char raw).
        let rate = SAMPLE_RATE;
        let samples_1x = (3.6 * f64::from(rate)) as usize;
        let samples_2x = samples_1x / 2;
        assert!(duration_ok_at(60, samples_1x, rate, 1.0));
        assert!(!duration_ok(60, samples_2x, rate), "unscaled, 2x audio looks too short");
        assert!(duration_ok_at(60, samples_2x, rate, 2.0));
    }
}
