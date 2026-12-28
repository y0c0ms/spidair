//! The half-duplex gate of the helper (design 5.5; VM-55; F9). While the canceller is not healthy and speech plays, the mic
//! is not forwarded to voice detection, and it opens 300 ms after playback ends. With a healthy canceller the gate never
//! closes: the user can talk over the reply (barge-in).

/// The time after playback ends before the mic opens again (VM-55: 300 ms).
pub const REOPEN_MS: u64 = 300;

/// The gate's state: whether speech plays, and when the mic opens again after it stops.
#[derive(Debug, Default)]
pub struct HalfDuplex {
    speaking: bool,
    reopen_at_ms: u64,
}

impl HalfDuplex {
    /// A gate with no speech playing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// One frame at `now_ms`: whether speech plays in it. The mic reopens `REOPEN_MS` after speech stops.
    pub fn frame(&mut self, now_ms: u64, speaking: bool) {
        if self.speaking && !speaking {
            self.reopen_at_ms = now_ms.saturating_add(REOPEN_MS);
        }
        self.speaking = speaking;
    }

    /// Whether the mic is gated at `now_ms`: only with a canceller that is not healthy, while speech plays or within
    /// `REOPEN_MS` after it.
    #[must_use]
    pub fn closed(&self, now_ms: u64, healthy: bool) -> bool {
        !healthy && (self.speaking || now_ms < self.reopen_at_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::{HalfDuplex, REOPEN_MS};

    /// Without a healthy canceller the mic is closed from the first played frame until `REOPEN_MS` after the last one.
    #[test]
    fn the_mic_is_closed_from_the_first_sample_until_300_ms_after_the_last() {
        let mut gate = HalfDuplex::new();
        assert!(!gate.closed(0, false), "nothing plays: open");
        gate.frame(100, true);
        assert!(gate.closed(100, false), "the first played sample closes it");
        gate.frame(400, false);
        assert!(
            gate.closed(400 + REOPEN_MS - 1, false),
            "still closed inside the window"
        );
        assert!(
            !gate.closed(400 + REOPEN_MS, false),
            "open at 300 ms after the last sample"
        );
    }

    /// A healthy canceller never gates the mic (full duplex).
    #[test]
    fn a_healthy_canceller_never_gates_the_mic() {
        let mut gate = HalfDuplex::new();
        gate.frame(0, true);
        assert!(!gate.closed(0, true));
    }
}
