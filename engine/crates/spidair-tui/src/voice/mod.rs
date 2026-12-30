//! Voice mode's screen parts in the TUI (spec VM-90 to VM-98, design section 12): the voice panel above the prompt
//! ([`strip`], drawn by [`render`]), the status line's strings ([`status`]), the controls and their hit areas
//! ([`controls`]) and the strip's keys ([`keys`]).
//!
//! The strip is a pure reducer over the state and the speech events, so it runs without the voice helper: the helper
//! and the STT and TTS clients (phases P2 to P5) send [`strip::SpeechEvent`]s to the app, and nothing here touches audio.

pub mod controls;
pub mod hold;
pub mod hold_render;
pub mod keys;
pub mod render;
pub mod status;
pub mod strip;

#[cfg(test)]
mod tests;

/// What the voice panel asks of the host: the helper process and the speech are the host's, the panel keeps the screen
/// state. Sent on the app's command channel as `AppCommand::Voice`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceCommand {
    /// Voice turns on: the host starts the helper.
    On,
    /// Voice turns off: the host stops the helper.
    Off,
    /// The mic is muted (`true`) or unmuted.
    Mute(bool),
    /// Speech stops: the rest of the current answer is dropped.
    Stop,
    /// Hold to speak: a recording whose words go into the prompt, with voice on or off.
    Hold(hold::Ask),
    /// The speed picked in the panel: the host speaks the next sentence at it.
    Speed(Speed),
}

/// The voice state the status line and the round button show (VM-91, VM-48). The shared type of the `spidair-voice`
/// crate is the same name; until that crate lands on the main branch this copy stands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceState {
    /// Voice mode is off: the round button shows the mic.
    Off,
    /// On and waiting for the user: "Listening...".
    Listening,
    /// A final transcript is ready and not yet sent: "Heard: \<words\>".
    Heard,
    /// The prompt is with the agent and no speech has started: "Thinking...".
    Thinking,
    /// The agent's speech plays: "Speaking: \<words\>".
    Speaking,
    /// The mic is muted: "Muted" (VM-97).
    Muted,
    /// Speech was stopped or barged in on: "Interrupted".
    Interrupted,
}

/// A speaking speed in hundredths (0.75 is 75). The panel's picker offers five (VM-94); the
/// setting takes any from 0.75 to 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Speed(u16);

impl Speed {
    /// The picker's values, in order: 0.75x, 1x, 1.25x, 1.5x and 2x.
    pub const PICKER: [Speed; 5] = [Speed(75), Speed(100), Speed(125), Speed(150), Speed(200)];
    /// The default: 1x.
    pub const NORMAL: Speed = Speed(100);

    /// The speed for `hundredths`, when it is one of the picker's values.
    #[must_use]
    pub fn from_hundredths(hundredths: u16) -> Option<Speed> {
        Self::PICKER.into_iter().find(|s| s.0 == hundredths)
    }

    /// The speed the host speaks at, which need not be one of the picker's values.
    #[must_use]
    pub fn spoken(hundredths: u16) -> Speed {
        Speed(hundredths)
    }

    /// The speed in hundredths.
    #[must_use]
    pub fn hundredths(self) -> u16 {
        self.0
    }

    /// The button's label: "1x", "1.5x", "0.75x" (VM-94).
    #[must_use]
    pub fn label(self) -> String {
        let whole = self.0 / 100;
        let frac = self.0 % 100;
        match frac {
            0 => format!("{whole}x"),
            f if f % 10 == 0 => format!("{whole}.{}x", f / 10),
            f => format!("{whole}.{f:02}x"),
        }
    }
}
