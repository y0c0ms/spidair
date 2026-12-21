//! The speech segmenter of the rig (VM-170): voiced frames decide the start and the end of an utterance. P2 uses the
//! frame energy; Silero replaces it in P3 (design 5.1). Times are sample indexes at 16 kHz.

use crate::dsp::{FRAME, RATE};

/// Consecutive voiced frames that make a speech start (5 frames, 160 ms, is at least the 150 ms of design 5.1).
const RUN: u64 = 5;
/// Frames after the last voiced frame that still count as voiced (bridges the dips of a voice, 128 ms).
const HANG: u32 = 4;

/// Milliseconds of a sample index.
#[must_use]
pub(crate) fn ms_of(sample: u64) -> u64 {
    sample * 1000 / u64::from(RATE)
}

/// A segmentation decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Speech started at `onset` (sample index).
    Start { onset: u64 },
    /// Speech ended: decided at `at`, with the voiced and the audio milliseconds of the utterance.
    End { at: u64, voiced_ms: u64, audio_ms: u64 },
}

#[derive(Debug, Clone, Copy)]
enum State {
    Quiet {
        run: u64,
        onset: u64,
    },
    Speech {
        start: u64,
        last_end: u64,
        voiced: u64,
        hang: u32,
    },
}

/// The segmenter: one state per open.
#[derive(Debug, Clone)]
pub(crate) struct Segmenter {
    silence: u64,
    state: State,
}

impl Segmenter {
    /// A segmenter that ends an utterance after `silence_ms` without voiced audio.
    #[must_use]
    pub(crate) fn new(silence_ms: u32) -> Self {
        Self {
            silence: u64::from(silence_ms) * u64::from(RATE) / 1000,
            state: State::Quiet { run: 0, onset: 0 },
        }
    }

    /// Feeds one frame that starts at sample `start`; returns the decision it causes, if any.
    pub(crate) fn push(&mut self, start: u64, voiced: bool) -> Option<Decision> {
        let end = start + FRAME as u64;
        match self.state {
            State::Quiet { run, onset } => {
                if !voiced {
                    self.state = State::Quiet { run: 0, onset: 0 };
                    return None;
                }
                let onset = if run == 0 { start } else { onset };
                if run + 1 < RUN {
                    self.state = State::Quiet { run: run + 1, onset };
                    return None;
                }
                let voiced_samples = RUN * FRAME as u64;
                self.state = State::Speech {
                    start: onset,
                    last_end: end,
                    voiced: voiced_samples,
                    hang: 0,
                };
                Some(Decision::Start { onset })
            }
            State::Speech {
                start: began,
                last_end,
                voiced: count,
                hang,
            } => {
                // A frame counts as voiced when it is voiced or inside the hangover; the span runs to the last counted frame.
                let (counted, hang) = if voiced {
                    (true, HANG)
                } else if hang > 0 {
                    (true, hang - 1)
                } else {
                    (false, 0)
                };
                let (count, last_end) = if counted {
                    (count + FRAME as u64, end)
                } else {
                    (count, last_end)
                };
                if end - last_end >= self.silence {
                    self.state = State::Quiet { run: 0, onset: 0 };
                    return Some(Decision::End {
                        at: end,
                        voiced_ms: ms_of(count),
                        audio_ms: ms_of(last_end - began),
                    });
                }
                self.state = State::Speech {
                    start: began,
                    last_end,
                    voiced: count,
                    hang,
                };
                None
            }
        }
    }
}
