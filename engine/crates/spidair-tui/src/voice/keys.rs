//! The strip's keys (VM-95, design 12.2 and 12.3): four chords, checked against the keybind table, and the focus rule
//! that keeps typed keys in the prompt.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// What a strip chord does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceKey {
    /// Voice on or off (the round button's key).
    Toggle,
    /// Opens or closes the speed picker.
    Speed,
    /// Mutes the mic (unmute by key is the same chord when muted).
    Mute,
    /// Stops the speech, as "stop" does.
    Stop,
}

/// The chords, in the grammar of [`crate::keys::Chord::parse`], with what they do.
pub const CHORDS: &[(&str, VoiceKey)] = &[
    ("alt+v", VoiceKey::Toggle),
    ("alt+s", VoiceKey::Speed),
    ("alt+u", VoiceKey::Mute),
    ("alt+x", VoiceKey::Stop),
];

/// Which box has the keys: the prompt, or the strip's picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The prompt: typed keys go to it.
    Prompt,
    /// The strip (its picker is open): arrows, Enter and Esc go to it.
    Strip,
}

/// The strip chord `key` is, if any.
#[must_use]
pub fn voice_key(key: KeyEvent) -> Option<VoiceKey> {
    if key.modifiers != KeyModifiers::ALT {
        return None;
    }
    let KeyCode::Char(c) = key.code else {
        return None;
    };
    CHORDS
        .iter()
        .find(|(id, _)| {
            id.strip_prefix("alt+")
                .is_some_and(|k| k.chars().eq(std::iter::once(c)))
        })
        .map(|(_, k)| *k)
}

/// Whether the strip takes `key` while `focus` holds the keys (`picker_open`: the picker is shown).
#[must_use]
pub fn strip_takes_key(focus: Focus, picker_open: bool, key: KeyEvent) -> bool {
    focus == Focus::Strip
        && picker_open
        && matches!(
            key.code,
            KeyCode::Esc | KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Enter
        )
}

/// The focus after `key` at `focus`: Esc at the strip returns it to the prompt.
#[must_use]
pub fn focus_after(focus: Focus, key: KeyEvent) -> Focus {
    if focus == Focus::Strip && key.code == KeyCode::Esc {
        Focus::Prompt
    } else {
        focus
    }
}
