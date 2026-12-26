//! When the devices of a live session are opened again after the mic stopped sending: the capture tool ended (the sound
//! server restarted, the stream was killed) or it hangs. Playback runs on the capture clock, so with no capture nothing
//! is heard and nothing is said. Pure: a clock in, what to do out; [`super::session`] does it.

use std::time::{Duration, Instant};

/// How long after the fault the devices are opened again: the tools of one server end one after another.
const SETTLE: Duration = Duration::from_millis(300);
/// The wait between two tries. A headset that changes its profile sends nothing for a second or two.
pub(crate) const AGAIN: Duration = Duration::from_secs(3);
/// A mic that is not back after this long is reported as gone.
const GIVE_UP: Duration = Duration::from_secs(12);

/// What the session does now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Wait,
    /// Open the devices again.
    Reopen,
    /// No microphone came back.
    GiveUp,
}

/// The mic's fault, if it has one.
#[derive(Debug, Default)]
pub(crate) struct Recovery {
    since: Option<Instant>,
    due: Option<Instant>,
}

impl Recovery {
    /// The mic stopped at `now`. False while an earlier fault is being repaired: the user was told of it.
    pub(crate) fn mic_lost(&mut self, now: Instant) -> bool {
        let news = self.since.is_none();
        self.since.get_or_insert(now);
        self.due.get_or_insert(now + SETTLE);
        news
    }

    /// A frame came. True when it ends a fault.
    pub(crate) fn heard(&mut self) -> bool {
        self.due = None;
        self.since.take().is_some()
    }

    pub(crate) fn step(&mut self, now: Instant) -> Step {
        let Some(since) = self.since else { return Step::Wait };
        if now.saturating_duration_since(since) >= GIVE_UP {
            *self = Self::default();
            return Step::GiveUp;
        }
        if self.due.is_some_and(|due| now >= due) {
            self.due = Some(now + AGAIN);
            return Step::Reopen;
        }
        Step::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::{AGAIN, GIVE_UP, Recovery, SETTLE, Step};
    use std::time::{Duration, Instant};

    #[test]
    fn the_devices_are_tried_again_until_a_frame_comes_or_the_mic_is_given_up() {
        let t = Instant::now();
        let just_before = |at: Instant| at.checked_sub(Duration::from_millis(1)).unwrap();
        let mut mic = Recovery::default();
        assert_eq!(mic.step(t), Step::Wait, "nothing is wrong");
        assert!(!mic.heard());
        assert!(mic.mic_lost(t));
        assert_eq!(mic.step(just_before(t + SETTLE)), Step::Wait);
        assert_eq!(mic.step(t + SETTLE), Step::Reopen);
        assert!(!mic.mic_lost(t + SETTLE), "the new tool stopped too: the same fault");
        assert_eq!(mic.step(just_before(t + SETTLE + AGAIN)), Step::Wait);
        assert_eq!(mic.step(t + SETTLE + AGAIN), Step::Reopen);
        assert!(mic.heard(), "the mic is back");
        assert_eq!(mic.step(t + GIVE_UP * 2), Step::Wait);
        let again = t + GIVE_UP * 2;
        assert!(mic.mic_lost(again));
        assert_eq!(mic.step(just_before(again + GIVE_UP)), Step::Reopen);
        assert_eq!(mic.step(again + GIVE_UP), Step::GiveUp);
        assert_eq!(mic.step(again + GIVE_UP * 2), Step::Wait, "said once");
    }
}
