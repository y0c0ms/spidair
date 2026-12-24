//! The wake word (VM-16, VM-17, VM-18, VM-193): off by default (`voice.wakeWord`), and while it is on one detector
//! thread listens locally for "Hey spidair". A detected word starts voice through the same start path as the round
//! button (`start_voice`), does nothing when voice is already on, and does nothing when the setting is off. The
//! detector itself (the synthetic-trained model, VM-18) is the helper's; this module owns the gating.

use crate::config::VoiceConfig;
use crate::types::VoiceState;

/// The detector threads that should run for `config` (VM-193): one while `voice.wakeWord` is on, none while it is off.
#[must_use]
pub fn detector_threads(config: &VoiceConfig) -> usize {
    usize::from(config.wake_word)
}

/// The one start path (VM-02, VM-17): the round button and a detected wake word both call it. It starts voice only when
/// voice is off; when voice is already on it returns `None` and nothing starts (VM-17, "already on").
pub fn start_voice<T>(state: VoiceState, start: impl FnOnce() -> T) -> Option<T> {
    (state == VoiceState::Off).then(start)
}

/// A detected "Hey spidair" (VM-17): with `voice.wakeWord` off nothing happens (`None`); with it on, the same
/// [`start_voice`] as the round button runs.
pub fn on_wake_word<T>(config: &VoiceConfig, state: VoiceState, start: impl FnOnce() -> T) -> Option<T> {
    if !config.wake_word {
        return None;
    }
    start_voice(state, start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn with_wake(on: bool) -> VoiceConfig {
        VoiceConfig {
            wake_word: on,
            ..VoiceConfig::default()
        }
    }

    #[test]
    fn vm193_wake_detector_only_when_on() {
        assert_eq!(detector_threads(&with_wake(false)), 0, "off: no detector thread");
        assert_eq!(detector_threads(&with_wake(true)), 1, "on: one detector thread");
        assert_eq!(detector_threads(&VoiceConfig::default()), 0, "the default is off");
    }

    #[test]
    fn vm16_wake_word_is_off_by_default_and_starts_nothing() {
        let starts = Cell::new(0);
        let started = on_wake_word(&VoiceConfig::default(), VoiceState::Off, || {
            starts.set(starts.get() + 1);
        });
        assert!(started.is_none(), "the default config ignores the word");
        assert_eq!(starts.get(), 0);
    }

    #[test]
    fn vm17_wake_event_with_setting_on_calls_the_button_start() {
        let button = start_voice(VoiceState::Off, || "started");
        let word = on_wake_word(&with_wake(true), VoiceState::Off, || "started");
        assert_eq!(button, Some("started"), "the button starts voice from off");
        assert_eq!(word, button, "the word calls the same start and gets the same result");
    }

    #[test]
    fn vm17_wake_word_while_voice_is_on_does_nothing() {
        let starts = Cell::new(0);
        let started = on_wake_word(&with_wake(true), VoiceState::Listening, || {
            starts.set(starts.get() + 1);
        });
        assert!(started.is_none());
        assert_eq!(starts.get(), 0, "no start call while voice is on");
    }

    #[test]
    fn vm17_setting_off_does_nothing_even_when_voice_is_off() {
        let starts = Cell::new(0);
        let started = on_wake_word(&with_wake(false), VoiceState::Off, || {
            starts.set(starts.get() + 1);
        });
        assert!(started.is_none());
        assert_eq!(starts.get(), 0);
    }
}
