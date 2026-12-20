//! `spidair-voice-io`: the voice helper process. It owns the audio devices, the speech segmenter and the echo canceller,
//! and talks JSON lines with the TUI (design 4.2). P2 is the rig: recorded input (`mic_file`), null sinks, the simulated
//! echo path, the canceller behind a trait, and the speech service clients (HTTP, a fake endpoint in the tests).

pub mod clients;
pub mod protocol;
pub mod rig;

mod canceller;
mod dsp;
mod echo_path;
mod gen_queue;
mod vad;
mod wav;
