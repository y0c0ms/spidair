//! away's unchanged-progress rule, extracted so `/loop` and away count a stalled loop the same way.
//!
//! The caller owns the fingerprint: a short string that changes whenever the work moved on (away fingerprints the
//! todo list, the loop fingerprint comes from whichever progress signal the host has). A round that repeats the last
//! fingerprint counts up; a round with a new one resets the count. Two in a row and the loop stops instead of nudging
//! a third time.

/// Rounds in a row whose progress fingerprint did not change before the loop stops (away's `MAX_UNCHANGED_NUDGES`).
pub const MAX_UNCHANGED_ROUNDS: u32 = 2;

/// One round's count: a new fingerprint resets it to 0, the same fingerprint counts up (away's rule, verbatim).
pub fn next_unchanged(previous: Option<&str>, unchanged: u32, fingerprint: &str) -> u32 {
    if previous == Some(fingerprint) {
        unchanged + 1
    } else {
        0
    }
}

/// Whether the stall rule stops the continuation: [`MAX_UNCHANGED_ROUNDS`] rounds in a row repeated the fingerprint.
pub fn stalled(unchanged: u32) -> bool {
    unchanged >= MAX_UNCHANGED_ROUNDS
}

/// The stall state both engines keep: the last fingerprint seen and how many rounds in a row repeated it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StallTracker {
    /// The fingerprint of the last round that observed one.
    fingerprint: Option<String>,
    /// Rounds in a row that repeated it.
    unchanged: u32,
}

impl StallTracker {
    /// One round with this fingerprint: updates the state and returns the new count.
    pub fn observe(&mut self, fingerprint: &str) -> u32 {
        self.unchanged = next_unchanged(self.fingerprint.as_deref(), self.unchanged, fingerprint);
        self.fingerprint = Some(fingerprint.to_owned());
        self.unchanged
    }

    /// How many rounds in a row repeated the last fingerprint.
    pub fn unchanged(&self) -> u32 {
        self.unchanged
    }

    /// The last fingerprint seen.
    pub fn fingerprint(&self) -> Option<&str> {
        self.fingerprint.as_deref()
    }

    /// Records the fingerprint without counting a round (away's ask/done branches: the state moved, the turn did not).
    pub fn set_fingerprint(&mut self, fingerprint: &str) {
        self.fingerprint = Some(fingerprint.to_owned());
    }

    /// The whole state at once, for the caller that knows it: away keeps its counters across an engine restart (the
    /// restart carries the extension state into the new process), and `set_fingerprint` alone would forget the count.
    pub fn restore(&mut self, fingerprint: Option<String>, unchanged: u32) {
        self.fingerprint = fingerprint;
        self.unchanged = unchanged;
    }

    /// Forgets the fingerprint and the count: a fresh loop, or a progress signal that has no value.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Whether the stall rule stops the continuation.
    pub fn stalled(&self) -> bool {
        stalled(self.unchanged)
    }
}
