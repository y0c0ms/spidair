//! The voice contract as one hidden notice (design 4.4, 8.1; VM-06, VM-101, VM-102, VM-103; F17).

/// The contract text (outline of design 8.1). The only place the rule is written; the system prompt is not changed.
pub const CONTRACT: &str = "Voice is on. Begin each answer with a block: a line that starts with SPOKEN: and holds one to three short sentences in plain words, with no code, paths, tables or links; then a line with three dashes; then the full answer. Only the SPOKEN block is read aloud.";
/// The notice at voice off (VM-06, design 4.4).
pub const VOICE_OFF: &str = "voice is off; answer as text";

/// Tracks whether the contract is in the conversation and sends it at most once per change.
#[derive(Debug, Default)]
pub struct Contract {
    voice_on: bool,
    in_context: bool,
}

impl Contract {
    /// Voice mode is off, and nothing is in the conversation.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Voice turns on or off. Returns the notice to send, if any: the contract at each turn-on, the off line at a
    /// turn-off, nothing when the state does not change.
    pub fn set_voice(&mut self, on: bool) -> Option<&'static str> {
        match (on, self.voice_on) {
            (true, false) => {
                self.voice_on = true;
                self.in_context = true;
                Some(CONTRACT)
            }
            (false, true) => {
                self.voice_on = false;
                Some(VOICE_OFF)
            }
            _ => None,
        }
    }

    /// A compaction removed the notice: the contract is sent again in the first turn after it (VM-102).
    pub fn compacted(&mut self) {
        self.in_context = false;
    }

    /// The first turn after a compaction: the contract if it is due. Returns the notice to send.
    pub fn next_turn(&mut self) -> Option<&'static str> {
        if self.voice_on && !self.in_context {
            self.in_context = true;
            return Some(CONTRACT);
        }
        None
    }

    /// A resume: with voice on, the contract is sent again (VM-102).
    pub fn resumed(&mut self) -> Option<&'static str> {
        if !self.voice_on {
            self.in_context = false;
            return None;
        }
        self.in_context = true;
        Some(CONTRACT)
    }

    /// A model switch: nothing is sent to the agent (VM-103, F17).
    pub fn model_switched(&mut self) -> Option<&'static str> {
        None
    }
}
