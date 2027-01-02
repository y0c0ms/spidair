//! `spidair-voice-io`: the voice helper process. It owns the audio devices, the speech segmenter and the echo canceller,
//! and talks JSON lines with the TUI (design 4.2). P2 is the rig: recorded input (`mic_file`), null sinks, the simulated
//! echo path, the canceller behind a trait, and the speech service clients (HTTP, a fake endpoint in the tests).

pub mod capture;
pub mod child;
pub mod clients;
pub mod device;
pub mod endpoint;
pub mod gate;
pub mod mode;
pub use spidair_voice::protocol;
pub mod rig;
pub mod stt;
pub mod supervise;
pub mod synth;
pub mod transcribe;

mod canceller;
mod dictate;
mod dsp;
mod ear;
mod echo_path;
mod gen_queue;
mod his_voice;
mod live;
mod phrases;
mod route;
mod silero;
mod speak_queue;
mod vad;
mod wav;
