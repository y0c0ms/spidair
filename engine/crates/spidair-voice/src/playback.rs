//! The playback sink: play one generation's sentence, stop a generation, gate the mic in half-duplex. Stopped answers
//! do not resume (VM-39), late audio of a stopped generation is discarded (VM-40), and nothing is queued after the user
//! leaves (VM-44).

use crate::types::{Generation, Pcm};

/// The output side of playback, implemented by the helper client or the rig's null sink.
pub trait PlaybackSink {
    /// Plays one sentence of a generation.
    fn play(&mut self, generation: Generation, pcm: &Pcm);
    /// Stops a generation and drops its queue (VM-39).
    fn stop(&mut self, generation: Generation);
    /// Half-duplex gate on or off (VM-55).
    fn gate(&mut self, on: bool);
}
