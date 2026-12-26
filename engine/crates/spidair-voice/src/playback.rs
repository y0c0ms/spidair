//! Playback by generation (design 5.2; VM-39, VM-40, VM-44; F7, F15).

use std::collections::VecDeque;

use crate::types::Pcm;

/// Silence after which nothing queued plays (VM-44, F7).
pub const SILENCE_LIMIT_MS: u64 = 30_000;

/// The generation of one answer is core's `types::Generation`: a stop makes a new one current; older audio is discarded.
pub use crate::types::Generation;

/// What a playback step did with a sentence's audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accepted {
    /// The sentence is queued in its generation.
    Queued,
    /// The generation was stopped: the audio is discarded (F15).
    Discarded,
}

/// The playback queue: sentences of the current generation only.
#[derive(Debug, Default)]
pub struct Playback {
    current: u64,
    queue: VecDeque<(Generation, String)>,
}

impl Playback {
    /// A playback with generation 0 current and nothing queued.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new answer: its generation becomes current and the queue of the old one is dropped.
    pub fn begin_answer(&mut self) -> Generation {
        self.current += 1;
        self.queue.clear();
        Generation(self.current)
    }

    /// The current generation.
    #[must_use]
    pub fn current(&self) -> Generation {
        Generation(self.current)
    }

    /// Queues a sentence for `generation`, if `generation` is still current.
    pub fn enqueue(&mut self, generation: Generation, sentence: &str) -> Accepted {
        if generation.0 != self.current {
            return Accepted::Discarded;
        }
        self.queue.push_back((generation, sentence.to_owned()));
        Accepted::Queued
    }

    /// Stop: drops the current generation and its queue; returns how many sentences were dropped.
    pub fn stop(&mut self) -> usize {
        let dropped = self.queue.len();
        self.queue.clear();
        self.current += 1;
        dropped
    }

    /// The next sentence to play, if any (its generation is current).
    pub fn next_sentence(&mut self) -> Option<(Generation, String)> {
        while let Some((generation, sentence)) = self.queue.pop_front() {
            if generation.0 == self.current {
                return Some((generation, sentence));
            }
        }
        None
    }

    /// The queued sentences (for tests and the strip).
    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Silence check (F7, VM-44): when neither a sentence start nor voiced audio is newer than 30 s, the queue is
    /// dropped. Returns how many sentences were dropped. The sentence already playing is not in the queue and finishes.
    pub fn tick(&mut self, now_ms: u64, last_start_ms: u64, last_voiced_ms: u64) -> usize {
        let quiet_since = last_start_ms.max(last_voiced_ms);
        if now_ms.saturating_sub(quiet_since) >= SILENCE_LIMIT_MS {
            let dropped = self.queue.len();
            self.queue.clear();
            // A new generation: audio of this one that is still being synthesised is discarded when it returns (F15).
            self.current += 1;
            return dropped;
        }
        0
    }
}

/// The output side of playback, implemented by the helper client or the rig's null sink.
pub trait PlaybackSink {
    /// Plays one sentence of a generation.
    fn play(&mut self, generation: Generation, pcm: &Pcm);
    /// Stops a generation and drops its queue (VM-39).
    fn stop(&mut self, generation: Generation);
    /// Half-duplex gate on or off (VM-55).
    fn gate(&mut self, on: bool);
}
