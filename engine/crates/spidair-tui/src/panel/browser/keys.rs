//! Terminal keys as the view's key inputs. Pure: a [`KeyEvent`] in, a [`ViewInput`] out. The app's own keys (Ctrl+X, F6,
//! Ctrl+L, Ctrl+C, Esc, Ctrl+R and Alt+arrows for the view) are decided before this mapping; see
//! [`super::BrowserView::key`].
//!
//! Printable characters send the key with its text; Shift is in the character, so the modifier bits stay 0 for them.
//! Named keys send their DOM name, with `text` only for Enter (`"\r"`, which pages need to submit a form). Ctrl and Alt
//! with a character send the key with the modifier bit and no text. Modifier bits: 1 alt, 2 ctrl, 4 meta, 8 shift.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton as TermButton};
use spidair_browser_view::{KeyAction, MouseButton, ViewInput};

/// The modifier bit of Alt.
pub(super) const ALT: u32 = 1;
/// The modifier bit of Ctrl.
pub(super) const CTRL: u32 = 2;
/// The modifier bit of Meta (Super).
pub(super) const META: u32 = 4;
/// The modifier bit of Shift.
pub(super) const SHIFT: u32 = 8;

/// The crossterm modifiers as the view's modifier bits.
pub(super) fn modifier_bits(modifiers: KeyModifiers) -> u32 {
    let mut bits = 0;
    if modifiers.contains(KeyModifiers::ALT) {
        bits |= ALT;
    }
    if modifiers.contains(KeyModifiers::CONTROL) {
        bits |= CTRL;
    }
    if modifiers.intersects(KeyModifiers::SUPER | KeyModifiers::META) {
        bits |= META;
    }
    if modifiers.contains(KeyModifiers::SHIFT) {
        bits |= SHIFT;
    }
    bits
}

/// The view's input for a key press, or `None` for a key the view has no name for.
pub(super) fn view_input(key: KeyEvent) -> Option<ViewInput> {
    let bits = modifier_bits(key.modifiers);
    match key.code {
        KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
            Some(press(c.to_string(), Some(c.to_string()), 0))
        }
        KeyCode::Char(c) => Some(press(c.to_string(), None, bits)),
        KeyCode::Enter => Some(press("Enter".to_owned(), Some("\r".to_owned()), bits)),
        KeyCode::Tab => Some(press("Tab".to_owned(), None, bits)),
        KeyCode::BackTab => Some(press("Tab".to_owned(), None, bits | SHIFT)),
        KeyCode::Backspace => Some(press("Backspace".to_owned(), None, bits)),
        KeyCode::Delete => Some(press("Delete".to_owned(), None, bits)),
        KeyCode::Home => Some(press("Home".to_owned(), None, bits)),
        KeyCode::End => Some(press("End".to_owned(), None, bits)),
        KeyCode::PageUp => Some(press("PageUp".to_owned(), None, bits)),
        KeyCode::PageDown => Some(press("PageDown".to_owned(), None, bits)),
        KeyCode::Up => Some(press("ArrowUp".to_owned(), None, bits)),
        KeyCode::Down => Some(press("ArrowDown".to_owned(), None, bits)),
        KeyCode::Left => Some(press("ArrowLeft".to_owned(), None, bits)),
        KeyCode::Right => Some(press("ArrowRight".to_owned(), None, bits)),
        KeyCode::F(n @ 1..=12) => Some(press(format!("F{n}"), None, bits)),
        _ => None,
    }
}

/// A full key press.
fn press(key: String, text: Option<String>, modifiers: u32) -> ViewInput {
    ViewInput::Key {
        action: KeyAction::Press,
        key,
        text,
        modifiers,
    }
}

/// A crossterm mouse button as the view's button.
pub(super) fn button(button: TermButton) -> MouseButton {
    match button {
        TermButton::Left => MouseButton::Left,
        TermButton::Middle => MouseButton::Middle,
        TermButton::Right => MouseButton::Right,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the expected inputs are all key presses: the helper reads like the mapping's Some"
    )]
    fn named(name: &str, text: Option<&str>, modifiers: u32) -> Option<ViewInput> {
        Some(ViewInput::Key {
            action: KeyAction::Press,
            key: name.to_owned(),
            text: text.map(str::to_owned),
            modifiers,
        })
    }

    #[test]
    fn printable_characters_send_their_text_and_no_modifier() {
        let plain = view_input(key(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(plain, named("a", Some("a"), 0));
        // Shift is in the character: an upper-case letter arrives as itself, with no shift bit.
        let upper = view_input(key(KeyCode::Char('A'), KeyModifiers::SHIFT));
        assert_eq!(upper, named("A", Some("A"), 0));
        assert_eq!(
            view_input(key(KeyCode::Char('é'), KeyModifiers::NONE)),
            named("é", Some("é"), 0)
        );
    }

    #[test]
    fn ctrl_and_alt_characters_send_the_key_with_the_bit_and_no_text() {
        assert_eq!(
            view_input(key(KeyCode::Char('k'), KeyModifiers::CONTROL)),
            named("k", None, CTRL)
        );
        assert_eq!(
            view_input(key(KeyCode::Char('k'), KeyModifiers::ALT | KeyModifiers::SHIFT)),
            named("k", None, ALT | SHIFT)
        );
    }

    #[test]
    fn named_keys_send_their_dom_names() {
        let cases = [
            (KeyCode::Backspace, "Backspace"),
            (KeyCode::Delete, "Delete"),
            (KeyCode::Tab, "Tab"),
            (KeyCode::Home, "Home"),
            (KeyCode::End, "End"),
            (KeyCode::PageUp, "PageUp"),
            (KeyCode::PageDown, "PageDown"),
            (KeyCode::Up, "ArrowUp"),
            (KeyCode::Down, "ArrowDown"),
            (KeyCode::Left, "ArrowLeft"),
            (KeyCode::Right, "ArrowRight"),
            (KeyCode::F(1), "F1"),
            (KeyCode::F(12), "F12"),
        ];
        for (code, name) in cases {
            assert_eq!(
                view_input(key(code, KeyModifiers::NONE)),
                named(name, None, 0),
                "{name}"
            );
        }
    }

    #[test]
    fn enter_sends_carriage_return_as_its_text() {
        assert_eq!(
            view_input(key(KeyCode::Enter, KeyModifiers::NONE)),
            named("Enter", Some("\r"), 0)
        );
    }

    #[test]
    fn back_tab_is_tab_with_shift_and_modifiers_pass_through_named_keys() {
        assert_eq!(
            view_input(key(KeyCode::BackTab, KeyModifiers::SHIFT)),
            named("Tab", None, SHIFT)
        );
        assert_eq!(
            view_input(key(KeyCode::Left, KeyModifiers::CONTROL | KeyModifiers::SHIFT)),
            named("ArrowLeft", None, CTRL | SHIFT)
        );
    }

    #[test]
    fn keys_without_a_name_are_not_sent() {
        assert_eq!(view_input(key(KeyCode::F(13), KeyModifiers::NONE)), None);
        assert_eq!(view_input(key(KeyCode::Insert, KeyModifiers::NONE)), None);
        assert_eq!(view_input(key(KeyCode::Null, KeyModifiers::NONE)), None);
    }

    #[test]
    fn modifier_bits_follow_the_wire_numbering() {
        assert_eq!(modifier_bits(KeyModifiers::ALT), 1);
        assert_eq!(modifier_bits(KeyModifiers::CONTROL), 2);
        assert_eq!(modifier_bits(KeyModifiers::SUPER), 4);
        assert_eq!(modifier_bits(KeyModifiers::SHIFT), 8);
        assert_eq!(modifier_bits(KeyModifiers::NONE), 0);
    }

    #[test]
    fn mouse_buttons_map_one_to_one() {
        assert_eq!(button(TermButton::Left), MouseButton::Left);
        assert_eq!(button(TermButton::Middle), MouseButton::Middle);
        assert_eq!(button(TermButton::Right), MouseButton::Right);
    }
}
