//! The Jobs view's clock: it turns a frame's instant into the unix times the rows carry. It reads the system clock once
//! and counts on with the instants, so a test can pin it; a suspend, which instants do not count on Linux, is added on
//! [`Clock::catch_up`].

use std::time::{Duration, Instant, SystemTime};

/// The system clock running this far ahead of the instants between two looks was a suspend (or a clock set forward),
/// not the jitter of reading two clocks.
const JUMPED: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub(super) struct Clock {
    /// An instant and the unix time in ms it stood at.
    anchor: (Instant, u64),
    /// The instant and the system time of the last look.
    seen: (Instant, SystemTime),
}

impl Clock {
    /// A clock that stands at `unix_ms` at the instant `at`.
    pub(super) fn new(at: Instant, unix_ms: u64) -> Self {
        Self {
            anchor: (at, unix_ms),
            seen: (at, SystemTime::now()),
        }
    }

    /// The unix time in ms `now` stands at.
    pub(super) fn unix_at(&self, now: Instant) -> u64 {
        let (_, unix) = self.anchor;
        unix.saturating_add(millis(self.since_start(now)))
    }

    /// The time from the clock's start to `now` (the phase of a running row's breath).
    pub(super) fn since_start(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.anchor.0)
    }

    /// Looks at the system clock: what it advanced more than the instants since the last look is added to the unix times.
    pub(super) fn catch_up(&mut self, now: Instant, wall: SystemTime) {
        let (at, then) = std::mem::replace(&mut self.seen, (now, wall));
        let passed = wall.duration_since(then).unwrap_or_default();
        let slept = passed.saturating_sub(now.saturating_duration_since(at));
        if slept >= JUMPED {
            self.anchor.1 = self.anchor.1.saturating_add(millis(slept));
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_hours(1);

    #[test]
    fn a_suspend_is_added_to_the_unix_time() {
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut clock = Clock::new(start, 1_000_000);
        clock.catch_up(start, wall);
        // Eight hours asleep: the system clock moved by them, the instants by a minute.
        let now = start + Duration::from_mins(1);
        clock.catch_up(now, wall + 8 * HOUR + Duration::from_mins(1));
        assert_eq!(clock.unix_at(now), 1_000_000 + 60_000 + 8 * 3_600_000);
        assert_eq!(clock.since_start(now), Duration::from_mins(1), "the breath goes on");
    }

    #[test]
    fn jitter_and_a_clock_set_back_move_nothing() {
        let start = Instant::now();
        let wall = SystemTime::now();
        let mut clock = Clock::new(start, 1_000_000);
        clock.catch_up(start, wall);
        let now = start + Duration::from_mins(1);
        clock.catch_up(now, wall + Duration::from_millis(61_900));
        assert_eq!(clock.unix_at(now), 1_060_000);
        clock.catch_up(now, wall);
        assert_eq!(clock.unix_at(now), 1_060_000);
    }
}
