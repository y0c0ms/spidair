//! `AltGr` on Windows. The console reports `AltGr` as Ctrl+Alt, so a character typed with it (`@`, `{`, `€` on a pt-PT or
//! de-DE layout) arrives as the chord Ctrl+Alt+char. The editor reads that chord as a shortcut and drops the character,
//! so the rule here makes it text: unless the chord is bound, the key is the character with Ctrl and Alt cleared.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{Chord, PANEL};

/// The key `event` stands for once `AltGr` is read as text. A printable character reported with exactly Ctrl and Alt
/// (Shift optional) becomes that character, with Ctrl and Alt cleared, when `windows` is the platform the event came
/// from and `bound` is false (its chord is bound in the keymap or the panel's keys). Any other event comes back as it
/// was: off Windows, `AltGr` already arrives as the plain character.
pub fn altgr_text_key(event: KeyEvent, windows: bool, bound: bool) -> KeyEvent {
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    let printable = matches!(event.code, KeyCode::Char(c) if !c.is_control());
    if !windows || bound || !printable || event.modifiers.difference(KeyModifiers::SHIFT) != altgr {
        return event;
    }
    KeyEvent {
        modifiers: event.modifiers.difference(altgr),
        ..event
    }
}

/// Whether a panel key is bound to `event` in any context (the panel's keys are fixed, not in `keybindings.json`).
pub fn panel_bound(event: KeyEvent) -> bool {
    let chord = Chord::of(event);
    PANEL
        .iter()
        .any(|row| row.keys.iter().any(|id| Chord::parse(id) == Some(chord)))
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEventKind;

    use super::*;

    const ALTGR: KeyModifiers = KeyModifiers::CONTROL.union(KeyModifiers::ALT);

    fn event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new_with_kind(code, modifiers, KeyEventKind::Press)
    }

    /// `AltGr` on a pt-PT layout types these; `\` and `~` are the ones the issue names.
    const ALTGR_CHARS: &str = "@{[]}\\~€";

    #[test]
    fn altgr_ctrl_alt_character_is_text_on_windows() {
        for c in ALTGR_CHARS.chars() {
            let typed = altgr_text_key(event(KeyCode::Char(c), ALTGR), true, false);
            assert_eq!(typed, event(KeyCode::Char(c), KeyModifiers::NONE), "AltGr+{c}");
        }
    }

    #[test]
    fn altgr_with_shift_is_text_on_windows_and_keeps_shift() {
        for c in ALTGR_CHARS.chars() {
            let shifted = ALTGR | KeyModifiers::SHIFT;
            let typed = altgr_text_key(event(KeyCode::Char(c), shifted), true, false);
            assert_eq!(typed, event(KeyCode::Char(c), KeyModifiers::SHIFT), "AltGr+Shift+{c}");
        }
    }

    #[test]
    fn a_bound_chord_keeps_its_key_on_windows() {
        let ctrl_alt_e = event(KeyCode::Char('e'), ALTGR);
        assert_eq!(altgr_text_key(ctrl_alt_e, true, true), ctrl_alt_e);
    }

    #[test]
    fn other_chords_are_not_altgr_text_on_windows() {
        let cases = [
            event(KeyCode::Char('@'), KeyModifiers::ALT),
            event(KeyCode::Char('@'), KeyModifiers::CONTROL),
            event(KeyCode::Char('@'), ALTGR | KeyModifiers::SUPER),
            event(KeyCode::Char('\\'), KeyModifiers::ALT),
            event(KeyCode::Enter, ALTGR),
            event(KeyCode::Char('\n'), ALTGR),
        ];
        for key in cases {
            assert_eq!(altgr_text_key(key, true, false), key, "{key:?}");
        }
    }

    #[test]
    fn off_windows_every_event_is_unchanged() {
        for c in ALTGR_CHARS.chars() {
            let key = event(KeyCode::Char(c), ALTGR);
            assert_eq!(altgr_text_key(key, false, false), key, "linux AltGr+{c}");
        }
    }

    #[test]
    fn panel_bound_finds_the_fixed_panel_keys_only() {
        assert!(panel_bound(event(KeyCode::Char('0'), KeyModifiers::ALT)));
        assert!(!panel_bound(event(KeyCode::Char('@'), ALTGR)));
    }
}
