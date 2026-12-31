//! What a key of the terminal is on a Windows keyboard.

use crate::{Key, Mods};

/// A key as Windows wants it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stroke {
    /// A key with its number, held modifiers, and whether it is one of the second block (arrows, Delete).
    Key { code: u16, mods: Mods, second: bool },
    /// A character that no key of this keyboard gives.
    Text(char),
}

/// Where the keyboard has a character: the number of its key, and shift, ctrl and alt as the bits 1, 2 and 4.
pub(crate) type Place = (u8, u8);

/// The stroke for `key`. `place` finds a character on the keyboard.
pub(crate) fn stroke(key: Key, mods: Mods, place: impl Fn(char) -> Option<Place>) -> Stroke {
    let named = |code: u16, second: bool| Stroke::Key { code, mods, second };
    match key {
        Key::Char(c) => character(c, mods, place),
        Key::F(number) => named(0x6f + u16::from(number), false),
        Key::Backspace => named(0x08, false),
        Key::Tab => named(0x09, false),
        Key::Enter => named(0x0d, false),
        Key::Esc => named(0x1b, false),
        Key::PageUp => named(0x21, true),
        Key::PageDown => named(0x22, true),
        Key::End => named(0x23, true),
        Key::Home => named(0x24, true),
        Key::Left => named(0x25, true),
        Key::Up => named(0x26, true),
        Key::Right => named(0x27, true),
        Key::Down => named(0x28, true),
        Key::Insert => named(0x2d, true),
        Key::Delete => named(0x2e, true),
    }
}

/// The strokes that type `text` into the page: a line end is Enter and a tab is Tab, other control codes are left out.
pub(crate) fn typed(text: &str) -> Vec<Stroke> {
    let named = |code: u16| Stroke::Key {
        code,
        mods: Mods::default(),
        second: false,
    };
    let mut after_cr = false;
    text.chars()
        .filter_map(|c| {
            let second_half = std::mem::replace(&mut after_cr, c == '\r') && c == '\n';
            match c {
                _ if second_half => None,
                '\r' | '\n' => Some(named(0x0d)),
                '\t' => Some(named(0x09)),
                c => (!c.is_control()).then_some(Stroke::Text(c)),
            }
        })
        .collect()
}

fn character(c: char, mods: Mods, place: impl Fn(char) -> Option<Place>) -> Stroke {
    let command = mods.ctrl || mods.alt;
    // A shortcut is its key: ctrl+shift+t comes as `T`.
    let wanted = if command { c.to_ascii_lowercase() } else { c };
    match place(wanted) {
        // AltGr is ctrl and alt together: with them the page would see a shortcut.
        Some((code, held)) if held & 0b110 == 0 => Stroke::Key {
            code: code.into(),
            mods: Mods {
                shift: held & 1 == 1 || command && mods.shift,
                ..mods
            },
            second: false,
        },
        _ => Stroke::Text(c),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
    };

    /// A keyboard with letters, `?` on shift and `@` on `AltGr`.
    fn place(c: char) -> Option<Place> {
        match c {
            'a'..='z' => Some((c.to_ascii_uppercase() as u8, 0)),
            'A'..='Z' => Some((c as u8, 1)),
            '?' => Some((0xdb, 1)),
            '@' => Some((0x32, 0b110)),
            _ => None,
        }
    }

    fn key(code: u16, mods: Mods) -> Stroke {
        Stroke::Key {
            code,
            mods,
            second: false,
        }
    }

    #[test]
    fn characters_are_their_keys_with_the_shift_they_need() {
        let shift = Mods { shift: true, ..NONE };
        assert_eq!(stroke(Key::Char('a'), NONE, place), key(0x41, NONE));
        for held in [NONE, shift] {
            assert_eq!(stroke(Key::Char('A'), held, place), key(0x41, shift));
            assert_eq!(stroke(Key::Char('?'), held, place), key(0xdb, shift));
        }
        assert_eq!(
            stroke(Key::Char('a'), shift, place),
            key(0x41, NONE),
            "caps lock with shift"
        );
    }

    #[test]
    fn a_character_without_a_key_of_its_own_is_text() {
        for c in ['é', '@', '😀'] {
            assert_eq!(stroke(Key::Char(c), NONE, place), Stroke::Text(c));
        }
    }

    #[test]
    fn a_shortcut_keeps_what_is_held() {
        let ctrl = Mods { ctrl: true, ..NONE };
        let both = Mods { shift: true, ..ctrl };
        let alt = Mods { alt: true, ..NONE };
        assert_eq!(stroke(Key::Char('l'), ctrl, place), key(0x4c, ctrl));
        for c in ['t', 'T'] {
            assert_eq!(stroke(Key::Char(c), both, place), key(0x54, both), "{c}");
        }
        assert_eq!(stroke(Key::Char('d'), alt, place), key(0x44, alt));
    }

    #[test]
    fn keys_with_names_have_their_numbers() {
        assert_eq!(stroke(Key::F(1), NONE, place), key(0x70, NONE));
        assert_eq!(stroke(Key::F(12), NONE, place), key(0x7b, NONE));
        assert_eq!(stroke(Key::Enter, NONE, place), key(0x0d, NONE));
        let shift = Mods { shift: true, ..NONE };
        assert_eq!(stroke(Key::Tab, shift, place), key(0x09, shift));
        for (name, code) in [
            (Key::Left, 0x25),
            (Key::Up, 0x26),
            (Key::Delete, 0x2e),
            (Key::PageDown, 0x22),
        ] {
            let wanted = Stroke::Key {
                code,
                mods: NONE,
                second: true,
            };
            assert_eq!(stroke(name, NONE, place), wanted, "{name:?}");
        }
    }

    /// A password manager types a word and Enter so fast that it comes as a paste: the page gets that, not the clipboard.
    #[test]
    fn typed_text_is_its_characters_with_enter_and_tab_as_keys() {
        let text = |c| Stroke::Text(c);
        let wanted = [
            text('a'),
            text(' '),
            text('é'),
            key(0x0d, NONE),
            text('b'),
            key(0x09, NONE),
            text('c'),
            key(0x0d, NONE),
        ];
        assert_eq!(typed("a é\r\nb\tc\n"), wanted);
        assert_eq!(
            typed("x\ry\u{7}"),
            [text('x'), key(0x0d, NONE), text('y')],
            "no other control codes"
        );
    }
}
