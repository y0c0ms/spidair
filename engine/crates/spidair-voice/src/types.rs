//! Core types shared by every voice module: the state (VM-91), the listening mode (VM-07, VM-08, VM-154), the echo
//! canceller state, the generation id (VM-39, VM-40), the speed with its bounds and step (VM-142, VM-37, VM-65, F22),
//! the PCM handed to playback, and the clock the tests use.

/// The voice state shown in the status line and the call row (VM-91).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VoiceState {
    /// Voice is off: no device open (VM-01, VM-03).
    Off,
    /// Listening for the user's speech.
    Listening,
    /// A final transcript is ready and shown as "Heard: ...".
    Heard,
    /// The agent is working and not yet speaking.
    Thinking,
    /// The agent's speech plays.
    Speaking,
    /// The mic is muted.
    Muted,
    /// Speech was stopped by barge-in or by the user.
    Interrupted,
}

/// How the mic listens once voice is on (VM-07, VM-08, VM-154).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The user just talks; barge-in is armed (operator decision O7).
    OpenMic,
    /// The user holds a key to talk: the fallback when the echo canceller is not healthy.
    PushToTalk,
}

/// The state the helper reports for the echo canceller (`ready.aec`, VM-12, VM-53).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AecState {
    /// The canceller module is loaded and its probe passed.
    Ok,
    /// The module is not available on this machine.
    Missing,
    /// The module is loaded but the probe failed (ERLE too low).
    Failed,
}

/// The listening mode for a canceller state: open mic only when the canceller is `ok` (VM-07, VM-08, VM-154).
#[must_use]
pub fn select_mode(aec: AecState) -> Mode {
    match aec {
        AecState::Ok => Mode::OpenMic,
        AecState::Missing | AecState::Failed => Mode::PushToTalk,
    }
}

/// The generation id of one answer's speech: a stop drops that generation (VM-39, VM-40).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Generation(pub u64);

impl Generation {
    /// The generation after this one.
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

/// The lowest speech speed (VM-142, F22).
pub const SPEED_MIN: f64 = 0.75;
/// The highest speech speed (VM-142, F22).
pub const SPEED_MAX: f64 = 2.0;
/// The step of "faster" and "slower" (VM-65).
pub const SPEED_STEP: f64 = 0.25;
/// The speed when nothing is set (VM-142).
pub const SPEED_DEFAULT: f64 = 1.0;

/// A speech speed refused for being outside 0.75 to 2.0, or not a number (VM-142).
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("voice.speed must be between 0.75 and 2.0, got {0}")]
pub struct SpeedError(pub f64);

/// A speech speed, always inside 0.75 to 2.0 (VM-142, VM-37, F22).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Speed(f64);

impl Speed {
    /// Accepts the value only when it is finite and inside 0.75 to 2.0, both ends included (VM-142).
    ///
    /// # Errors
    /// Returns [`SpeedError`] for any other value.
    pub fn new(value: f64) -> Result<Self, SpeedError> {
        if value.is_finite() && (SPEED_MIN..=SPEED_MAX).contains(&value) {
            Ok(Self(value))
        } else {
            Err(SpeedError(value))
        }
    }

    /// Clamps a value into the range; NaN becomes the default (VM-65).
    #[must_use]
    pub fn clamp(value: f64) -> Self {
        if value.is_nan() {
            Self::default()
        } else {
            Self(value.clamp(SPEED_MIN, SPEED_MAX))
        }
    }

    /// The speed as a number.
    #[must_use]
    pub const fn get(self) -> f64 {
        self.0
    }

    /// One step faster or slower, clamped to the bounds (VM-65, VM-37).
    #[must_use]
    pub fn step(self, faster: bool) -> Self {
        Self::clamp(self.0 + if faster { SPEED_STEP } else { -SPEED_STEP })
    }
}

impl Default for Speed {
    fn default() -> Self {
        Self(SPEED_DEFAULT)
    }
}

/// Speech samples as the TTS service returns them: PCM s16 at its rate (design 6.2).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pcm {
    /// Samples per second (24 000 from the TTS service).
    pub sample_rate_hz: u32,
    /// Mono samples.
    pub samples: Vec<i16>,
}

/// A clock in milliseconds, so the tests run without wall time (design section 19).
pub trait Clock {
    /// Milliseconds since an arbitrary fixed point.
    fn now_ms(&self) -> u64;
}
