//! Voice mode's pure logic: the state, the listening mode, the settings and their validation, the speech text pass,
//! the answer parser, the closed answer sets, the phrase registry, the echo matcher, the barge-in rules and the log
//! lines. No I/O here: the helper process (`spidair-voice-io`), the HTTP clients and the TUI own the effects. The
//! requirement ids (VM-nn) and the decisions are in `docs/engine/design/voice-mode.md` and
//! `docs/engine/specs/voice-mode/spec.md`; each module's doc names the ids it implements.

pub mod ack;
pub mod answer;
pub mod away;
pub mod barge;
pub mod config;
pub mod corrections;
pub mod echo;
pub mod endpoint;
mod fold;
pub mod helper_gate;
pub mod log;
pub mod metrics;
pub mod mode;
pub mod notice;
pub mod owner;
pub mod phrases;
pub mod playback;
pub mod progress;
pub mod protocol;
pub mod question;
pub mod speech;
pub mod state;
pub mod status_say;
pub mod stt;
pub mod supervise;
pub mod transcript;
pub mod tts;
pub mod tts_check;
pub mod turn;
pub mod types;
pub mod wake;

mod sync;

pub use config::{ConfigError, ModeSetting, VoiceConfig, is_local_endpoint, missing_endpoints};
pub use mode::{ModeError, resolve_mode};
pub use owner::{Claim, Owner, OwnerFile};
pub use playback::PlaybackSink;
pub use stt::{SttClient, SttError};
pub use tts::{TtsClient, TtsError};
pub use types::{AecState, Clock, Generation, Mode, Pcm, Speed, SpeedError, VoiceState, select_mode};
pub use wake::{on_wake_word, start_voice};
