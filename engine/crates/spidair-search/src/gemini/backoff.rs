//! Load control: fewer active tabs when answers slow down, and a pool-wide pause after Google says "limit".

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Answer times kept for the rolling median.
const WINDOW: usize = 5;
/// Samples needed before deciding anything.
const MIN_SAMPLES: usize = 3;
/// A median above this is slow whatever the baseline.
const SLOW_SECS: f64 = 20.0;

/// What to do with the number of active tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Keep,
    Shrink,
    Grow,
}

/// Rolling window of answer times; shrinks the active tab count when the median rises above twice the
/// baseline (the best median seen) or above 20 s, and grows it back when answers are fast again.
#[derive(Debug)]
pub(crate) struct Backoff {
    window: VecDeque<f64>,
    baseline: Option<f64>,
    active: usize,
    max: usize,
}

impl Backoff {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            window: VecDeque::new(),
            baseline: None,
            active: max,
            max,
        }
    }

    /// Tabs that may work at once.
    pub(crate) fn active(&self) -> usize {
        self.active
    }

    /// Records one answer time in seconds and says how the active tab count changes.
    pub(crate) fn record(&mut self, secs: f64) -> Change {
        if self.window.len() == WINDOW {
            self.window.pop_front();
        }
        self.window.push_back(secs);
        if self.window.len() < MIN_SAMPLES {
            return Change::Keep;
        }
        let mut sorted: Vec<f64> = self.window.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let median = sorted[sorted.len() / 2];
        let baseline = self.baseline.map_or(median, |b| b.min(median));
        self.baseline = Some(baseline);
        let slow = median > 2.0 * baseline || median > SLOW_SECS;
        let change = if slow && self.active > 1 {
            self.active -= 1;
            Change::Shrink
        } else if !slow && median <= 1.5 * baseline && self.active < self.max {
            self.active += 1;
            Change::Grow
        } else {
            return Change::Keep;
        };
        self.window.clear();
        change
    }
}

/// Pool-wide pause after a limit or unusual-traffic page: 60 s, doubling per strike, at most 30 min.
#[derive(Debug)]
pub(crate) struct Cooldown {
    base: Duration,
    strikes: u32,
    until: Option<Instant>,
}

const MAX_COOLDOWN: Duration = Duration::from_mins(30);

impl Cooldown {
    pub(crate) fn new(base: Duration) -> Self {
        Self {
            base,
            strikes: 0,
            until: None,
        }
    }

    /// Time left in the pause at `now`, if any.
    pub(crate) fn remaining(&self, now: Instant) -> Option<Duration> {
        self.until
            .map(|u| u.saturating_duration_since(now))
            .filter(|d| !d.is_zero())
    }

    /// Starts the next, longer pause at `now` and returns its length. A pause already running is kept, so several
    /// refusals from one limit event do not double it.
    pub(crate) fn strike(&mut self, now: Instant) -> Duration {
        if let Some(left) = self.remaining(now) {
            return left;
        }
        let pause = self.base.saturating_mul(1 << self.strikes.min(16)).min(MAX_COOLDOWN);
        self.strikes += 1;
        self.until = Some(now + pause);
        pause
    }

    /// A good answer resets the doubling. A running pause stays: the answer may be from a question sent before the limit.
    pub(crate) fn clear(&mut self) {
        self.strikes = 0;
    }

    /// How many limit strikes the current pause followed.
    #[cfg(test)]
    pub(crate) fn strikes(&self) -> u32 {
        self.strikes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_answers_keep_all_tabs() {
        let mut b = Backoff::new(3);
        for s in [6.0, 5.5, 6.5, 6.0, 7.0, 5.0, 8.0] {
            assert_eq!(b.record(s), Change::Keep);
        }
        assert_eq!(b.active(), 3);
    }

    #[test]
    fn slow_median_shrinks_to_one_then_fast_grows_back() {
        let mut b = Backoff::new(3);
        for s in [5.0, 5.0, 5.0] {
            b.record(s);
        }
        // Median rises above 2x the 5 s baseline: one tab less, window cleared.
        assert_eq!(b.record(11.0), Change::Keep, "median of 5,5,11 is still 5");
        assert_eq!(b.record(12.0), Change::Keep);
        assert_eq!(b.record(13.0), Change::Shrink);
        assert_eq!(b.active(), 2);
        assert_eq!(b.record(30.0), Change::Keep, "needs fresh samples after a change");
        b.record(30.0);
        assert_eq!(b.record(30.0), Change::Shrink);
        assert_eq!(b.active(), 1);
        for _ in 0..5 {
            assert_eq!(b.record(40.0), Change::Keep, "never below one tab");
        }
        b.record(5.0);
        b.record(5.0);
        assert_eq!(b.record(5.0), Change::Grow, "median of 40,40,5,5,5 is fast again");
        assert_eq!(b.active(), 2);
    }

    #[test]
    fn fast_again_restores_one_tab_at_a_time() {
        let mut b = Backoff::new(3);
        for s in [4.0, 4.0, 4.0, 25.0, 25.0, 25.0, 25.0, 25.0, 25.0] {
            b.record(s);
        }
        assert_eq!(b.active(), 1);
        b.record(5.0);
        b.record(5.0);
        assert_eq!(b.record(5.0), Change::Grow);
        assert_eq!(b.active(), 2);
        b.record(5.0);
        b.record(5.0);
        assert_eq!(b.record(5.0), Change::Grow);
        assert_eq!(b.active(), 3);
        for _ in 0..3 {
            assert_eq!(b.record(5.0), Change::Keep, "already at max");
        }
    }

    #[test]
    fn over_twenty_seconds_is_slow_without_a_fast_baseline() {
        let mut b = Backoff::new(4);
        b.record(21.0);
        b.record(22.0);
        assert_eq!(b.record(23.0), Change::Shrink);
        assert_eq!(b.active(), 3);
    }

    #[test]
    fn cooldown_doubles_and_caps() {
        let t0 = Instant::now();
        let mut c = Cooldown::new(Duration::from_mins(1));
        assert_eq!(c.remaining(t0), None);
        assert_eq!(c.strike(t0), Duration::from_mins(1));
        assert_eq!(c.remaining(t0 + Duration::from_secs(10)), Some(Duration::from_secs(50)));
        assert_eq!(
            c.strike(t0 + Duration::from_secs(10)),
            Duration::from_secs(50),
            "a strike during a pause keeps it"
        );
        assert_eq!(c.remaining(t0 + Duration::from_mins(1)), None);
        let mut now = t0 + Duration::from_mins(1);
        assert_eq!(c.strike(now), Duration::from_mins(2));
        for _ in 0..20 {
            now += Duration::from_mins(31);
            c.strike(now);
        }
        now += Duration::from_mins(31);
        assert_eq!(c.strike(now), MAX_COOLDOWN);
        c.clear();
        assert_eq!(
            c.remaining(now),
            Some(MAX_COOLDOWN),
            "a late good answer does not end the pause"
        );
        now += Duration::from_mins(31);
        assert_eq!(c.strike(now), Duration::from_mins(1));
    }
}
