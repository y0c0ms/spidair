//! Voice mode in one crate: the voice notices (design voice-mode.md section 4.4; spec VM-06, VM-101, VM-102, F17) and the
//! voice phrases (section 9; F21): the built-in control phrases, the extension phrases and their registry, the navigation
//! phrases, and the run state the control phrases act on. The phrase logic is pure: the helper, the TTS and the TUI strip
//! are not here. Routing order (9.1): control, extension, navigation, then a prompt.

pub mod dispatch;
pub mod notice;
pub mod phrases;
pub mod registry;
pub mod state;

pub use dispatch::{Handled, handle_utterance};
pub use phrases::{Builtin, BuiltinKind, Control, Route, builtins, match_control, normalise, open_phrase, route};
pub use registry::{Entry, PhraseRegistry, Refusal};
pub use state::{
    Act, PROGRESS_MAX_SECS, PROGRESS_MIN_SECS, RunGate, RunState, SPEED_MAX, SPEED_MIN, decide, speed_label,
    status_sentence,
};
