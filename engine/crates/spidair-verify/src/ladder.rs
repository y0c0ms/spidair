//! The effort ladder's state and on/off rule. Pure.
//!
//! The model starts at `low` thinking. After the first failed verify it moves to `medium`, once. The level is read when
//! the request effort is fixed (the session's first request, and the first after a compaction), not per request: a
//! request effort that changed mid-session would bust the prompt cache. So the switch reaches the requests at the next
//! compaction, and the failed verify is recorded at once. A request with thinking off is left alone (Node rewrote only a
//! payload that already carried a reasoning effort).

use spidair_types::ThinkingLevel;

/// The level of a session's first request.
pub const START: ThinkingLevel = ThinkingLevel::Low;
/// The level after the first failed verify.
pub const AFTER_FAILURE: ThinkingLevel = ThinkingLevel::Medium;

/// On or off. `SPIDAIR_EFFORT_LADDER` (`0` or `1`) beats the saved setting, which beats the default: on in the headless
/// profile, and in a run with no UI when `headless_default` is set. Any other env value is ignored.
#[must_use]
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "the five inputs of the rule, named at each call"
)]
pub fn ladder_enabled(
    saved: Option<bool>,
    headless: bool,
    has_ui: bool,
    env: Option<&str>,
    headless_default: bool,
) -> bool {
    match env {
        Some("0") => return false,
        Some("1") => return true,
        _ => {}
    }
    if let Some(on) = saved {
        return on;
    }
    if headless {
        return true;
    }
    headless_default && !has_ui
}

/// The ladder of one session. Disabled, it never changes a request.
#[derive(Debug, Clone)]
pub struct Ladder {
    enabled: bool,
    level: ThinkingLevel,
    switched: bool,
}

impl Ladder {
    /// A new session's ladder: at `START`, not yet switched.
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            level: START,
            switched: false,
        }
    }

    /// Whether the ladder is on.
    #[must_use]
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The level the next request uses.
    #[must_use]
    pub fn level(&self) -> ThinkingLevel {
        self.level
    }

    /// Records one verify result. Returns `true` when this call made the switch (`START` to `AFTER_FAILURE`). Only the
    /// first failure switches; a success never does.
    pub fn verify(&mut self, ok: bool) -> bool {
        if !self.enabled || ok || self.switched {
            return false;
        }
        self.level = AFTER_FAILURE;
        self.switched = true;
        true
    }

    /// The thinking level for a request whose configured level is `base`: the ladder's level when the ladder is on and
    /// reasoning is on (`base` is not off), else `base` unchanged.
    #[must_use]
    pub fn thinking(&self, base: ThinkingLevel) -> ThinkingLevel {
        if self.enabled && base != ThinkingLevel::Off {
            self.level
        } else {
            base
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enablement_precedence() {
        // no saved value: the profile decides; on only in headless
        assert!(ladder_enabled(None, true, true, None, false));
        assert!(!ladder_enabled(None, false, true, None, false));
        assert!(!ladder_enabled(None, false, false, None, false));
        // a saved value beats the profile default, both ways
        assert!(!ladder_enabled(Some(false), true, true, None, false));
        assert!(ladder_enabled(Some(true), false, true, None, false));
        // env 0 and 1 beat the saved value and the profile
        assert!(!ladder_enabled(Some(true), false, true, Some("0"), false));
        assert!(!ladder_enabled(None, true, true, Some("0"), false));
        assert!(ladder_enabled(Some(false), false, true, Some("1"), false));
        assert!(ladder_enabled(None, false, true, Some("1"), false));
        // other env values are ignored
        assert!(ladder_enabled(None, true, true, Some("yes"), false));
        assert!(!ladder_enabled(None, false, true, Some(""), false));
        assert!(ladder_enabled(Some(true), false, true, Some("true"), false));
    }

    #[test]
    fn headless_default_turns_the_ladder_on_for_a_run_with_no_ui_only() {
        assert!(ladder_enabled(None, false, false, None, true));
        assert!(!ladder_enabled(None, false, true, None, true));
        assert!(!ladder_enabled(None, false, false, None, false));
        assert!(!ladder_enabled(Some(false), false, false, None, true));
        assert!(!ladder_enabled(None, false, false, Some("0"), true));
    }

    #[test]
    fn a_failed_verify_switches_low_to_medium_once() {
        let mut l = Ladder::new(true);
        assert_eq!(l.level(), ThinkingLevel::Low);
        assert!(!l.verify(true));
        assert_eq!(l.level(), ThinkingLevel::Low);
        assert!(l.verify(false));
        assert_eq!(l.level(), ThinkingLevel::Medium);
        assert!(!l.verify(false));
        assert!(!l.verify(true));
        assert_eq!(l.level(), ThinkingLevel::Medium);
    }

    #[test]
    fn a_disabled_ladder_never_switches_nor_changes_a_request() {
        let mut l = Ladder::new(false);
        assert!(!l.verify(false));
        assert_eq!(l.thinking(ThinkingLevel::High), ThinkingLevel::High);
    }

    #[test]
    fn the_request_level_is_the_ladder_level_only_while_reasoning_is_on() {
        let mut l = Ladder::new(true);
        assert_eq!(l.thinking(ThinkingLevel::High), ThinkingLevel::Low);
        assert_eq!(l.thinking(ThinkingLevel::Off), ThinkingLevel::Off);
        l.verify(false);
        assert_eq!(l.thinking(ThinkingLevel::High), ThinkingLevel::Medium);
    }

    #[test]
    fn reset_by_a_new_session_is_a_new_ladder() {
        let mut l = Ladder::new(true);
        l.verify(false);
        let fresh = Ladder::new(true);
        assert_eq!(fresh.level(), ThinkingLevel::Low);
        assert!(fresh.enabled());
    }
}
