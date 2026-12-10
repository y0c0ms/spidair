//! omp's `loop-limit.ts`: the bound as the operator typed it ([`Limit`]), and the running bound a loop consumes
//! ([`Bound`]).
//!
//! A count of rounds and a deadline are the only two bounds. A count is consumed by [`Bound::take_round`], a duration
//! never is: a deadline is a clock, so a round that arrives before it passes is allowed. `now_ms` is always the
//! caller's clock (epoch or monotonic, the same one throughout), so nothing here reads a clock itself.

/// A bound as the operator typed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Limit {
    /// Stop after this many continuations.
    Iterations(u32),
    /// Stop when this much time has passed.
    Duration {
        /// The length of the bound in milliseconds.
        ms: u64,
    },
}

impl Limit {
    /// The running bound this limit starts at `now_ms` (omp's `startLimit`): the count as given, the deadline as
    /// `now_ms` plus the length.
    pub fn start(self, now_ms: f64) -> Bound {
        match self {
            Self::Iterations(iterations) => Bound::Iterations {
                initial: iterations,
                remaining: iterations,
            },
            Self::Duration { ms } => Bound::Duration {
                ms,
                deadline_ms: now_ms + millis(ms),
            },
        }
    }

    /// omp's `describeLimit`: `10 iterations`, `10 minutes`.
    pub fn describe(self) -> String {
        match self {
            Self::Iterations(iterations) => count(u64::from(iterations), "iteration"),
            Self::Duration { ms } => describe_duration(ms),
        }
    }
}

/// A running bound: omp's `loop-limit.ts` (`startLimit` / `takeRound` / `reached` / the deadline).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bound {
    /// A count of continuations, as many as the operator typed and as many as are left.
    Iterations {
        /// The count the operator typed.
        initial: u32,
        /// How many continuations are still allowed.
        remaining: u32,
    },
    /// A deadline.
    Duration {
        /// The length of the bound in milliseconds.
        ms: u64,
        /// The clock time, in milliseconds, at which the bound is up.
        deadline_ms: f64,
    },
}

impl Bound {
    /// The bound as it was typed.
    pub fn limit(self) -> Limit {
        match self {
            Self::Iterations { initial, .. } => Limit::Iterations(initial),
            Self::Duration { ms, .. } => Limit::Duration { ms },
        }
    }

    /// Whether a continuation may run now, using one up (omp's `takeRound`). A duration never consumes: it answers
    /// whether `now_ms` is still before its deadline.
    pub fn take_round(&mut self, now_ms: f64) -> bool {
        match self {
            Self::Iterations { remaining, .. } => match remaining.checked_sub(1) {
                Some(left) => {
                    *remaining = left;
                    true
                }
                None => false,
            },
            Self::Duration { deadline_ms, .. } => now_ms < *deadline_ms,
        }
    }

    /// Whether the bound is up (omp's `reached`): the count is used up, or the deadline has passed. Consumes nothing,
    /// so a caller can ask before it runs anything that would otherwise happen once more for a finished loop.
    pub fn reached(&self, now_ms: f64) -> bool {
        match *self {
            Self::Iterations { remaining, .. } => remaining == 0,
            Self::Duration { deadline_ms, .. } => now_ms >= deadline_ms,
        }
    }

    /// The bound as the footer says it: `3/10` (rounds used of the count) or `4m left`.
    pub fn label(&self, now_ms: f64) -> String {
        match *self {
            Self::Iterations { initial, remaining } => {
                format!("{}/{initial}", initial.saturating_sub(remaining))
            }
            Self::Duration { deadline_ms, .. } => {
                format!("{} left", short_duration(whole_ms(deadline_ms - now_ms)))
            }
        }
    }

    /// omp's `describeLimit` for a running bound: `10 iterations`, `10 minutes`.
    pub fn describe(&self) -> String {
        self.limit().describe()
    }
}

/// `10 minutes`, `1 hour`, `30 seconds`: omp's duration words, in the largest whole unit.
pub fn describe_duration(ms: u64) -> String {
    if ms.is_multiple_of(3_600_000) {
        return count(ms / 3_600_000, "hour");
    }
    if ms.is_multiple_of(60_000) {
        return count(ms / 60_000, "minute");
    }
    if ms.is_multiple_of(1_000) {
        return count(ms / 1_000, "second");
    }
    format!("{} seconds", millis(ms) / 1_000.0)
}

/// The short form of a duration: `45s`, `10m`, `2h`. Whole units only, so a fraction falls to the smaller unit
/// (`90_000` is `90s`, not `1.5m`, and `1_500` is `1500ms`): a footer that rounded down would claim time the loop
/// does not have.
pub fn short_duration(ms: u64) -> String {
    if ms >= 3_600_000 && ms.is_multiple_of(3_600_000) {
        format!("{}h", ms / 3_600_000)
    } else if ms >= 60_000 && ms.is_multiple_of(60_000) {
        format!("{}m", ms / 60_000)
    } else if ms >= 1_000 && ms.is_multiple_of(1_000) {
        format!("{}s", ms / 1_000)
    } else {
        format!("{ms}ms")
    }
}

/// `n` of `unit`, plural unless `n` is 1: `1 iteration`, `10 iterations`.
fn count(n: u64, unit: &str) -> String {
    if n == 1 {
        format!("{n} {unit}")
    } else {
        format!("{n} {unit}s")
    }
}

/// Milliseconds as a float, for the clocks the engine is handed.
#[expect(
    clippy::cast_precision_loss,
    reason = "a loop bound is seconds to hours, far below f64's exact integer range"
)]
fn millis(ms: u64) -> f64 {
    ms as f64
}

/// A float duration as whole milliseconds, 0 once it has passed (the footer must not say `-3s left`).
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to the non-negative side and truncated to whole milliseconds"
)]
fn whole_ms(ms: f64) -> u64 {
    if ms <= 0.0 { 0 } else { ms as u64 }
}
