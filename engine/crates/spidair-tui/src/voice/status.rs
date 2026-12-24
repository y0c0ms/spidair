//! The status line's strings (VM-91, VM-23, D5) and the failure texts the strip shows (F13, F16).

use std::time::Duration;

use super::VoiceState;

/// F13: the speech-to-text endpoint refused or does not answer (VM-22), found before anything was said.
pub const TRANSCRIPTION_DOWN: &str = "Transcription is down: check voice.sttUrl";
/// F13 for a recording: it is kept and sent again, and nothing new is heard until then.
pub const TRANSCRIPTION_WAITS: &str = "Transcription is down: last words kept, not listening";
/// The mic sends nothing, and is opened again.
pub const MIC_STOPPED: &str = "The microphone stopped: trying to open it again";
/// The speech service answers, but it will not take one recording.
pub const TRANSCRIPTION_LOST: &str = "That was not transcribed: say it again";
/// F16: the voice helper exited; voice is off (the text is this build's; the design gives no quoted text).
pub const HELPER_STOPPED: &str = "Voice off: the voice helper stopped";

/// The status line for `state`: `heard` is the final transcript ("Heard: ..."), `first_words` the start of the answer
/// being spoken ("Speaking: ...").
#[must_use]
pub fn status_text(state: VoiceState, heard: &str, first_words: &str) -> String {
    match state {
        VoiceState::Off => "Voice off".to_owned(),
        VoiceState::Listening => "Listening...".to_owned(),
        VoiceState::Heard => format!("Heard: {heard}"),
        VoiceState::Thinking => "Thinking...".to_owned(),
        VoiceState::Speaking => format!("Speaking: {first_words}"),
        VoiceState::Muted => "Muted".to_owned(),
        VoiceState::Interrupted => "Interrupted".to_owned(),
    }
}

/// The call row's elapsed time as `MM:SS` (minutes may pass 59).
#[must_use]
pub fn elapsed_text(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// The remote-provider note (VM-98): "Your words go to \<provider\> as text, like typing."
#[must_use]
pub fn remote_note_text(provider: &str) -> String {
    format!("Your words go to {provider} as text, like typing.")
}
