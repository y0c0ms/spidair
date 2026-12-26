//! Mouse and key events for the browser, given to the X server as if they came from its own devices.

use std::collections::HashMap;

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _};
use x11rb::protocol::xproto::{KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::{Button, Error, Key, Mods, Result};

const SHIFT: u32 = 0xffe1;
const CTRL: u32 = 0xffe3;
const ALT: u32 = 0xffe9;
/// How many characters that are not on the keyboard have a key at the same time.
const SPARE: usize = 8;

/// Where a character is on the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Place {
    code: u8,
    shift: bool,
}

/// The keyboard: the place of each symbol, and the unused keys that get a symbol it does not have.
#[derive(Debug, Default)]
pub(crate) struct Keyboard {
    places: HashMap<u32, Place>,
    spare: Vec<u8>,
    /// The symbols on the spare keys, by position in `spare`.
    lent: Vec<u32>,
    next: usize,
}

impl Keyboard {
    pub(crate) fn read(conn: &RustConnection) -> Result<Self> {
        let failed = |error: &dyn std::fmt::Display| Error::Server(error.to_string());
        let (low, high) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let count = u8::try_from((low..=high).count()).unwrap_or(u8::MAX);
        let map = conn
            .get_keyboard_mapping(low, count)
            .map_err(|error| failed(&error))?
            .reply()
            .map_err(|error| failed(&error))?;
        Ok(Self::from_rows(
            low,
            map.keysyms.chunks(usize::from(map.keysyms_per_keycode).max(1)),
        ))
    }

    fn from_rows<'a>(low: u8, rows: impl Iterator<Item = &'a [u32]>) -> Self {
        let mut keyboard = Self::default();
        for (code, symbols) in (low..=u8::MAX).zip(rows) {
            if symbols.iter().all(|symbol| *symbol == 0) {
                keyboard.spare.push(code);
                continue;
            }
            for (symbol, shift) in symbols.iter().zip([false, true]).filter(|(symbol, _)| **symbol != 0) {
                keyboard.places.entry(*symbol).or_insert(Place { code, shift });
            }
        }
        keyboard.spare.truncate(SPARE);
        keyboard
    }

    /// The place of `symbol`, and whether it must be put there first.
    fn place(&mut self, symbol: u32) -> Option<(Place, bool)> {
        if let Some(place) = self.places.get(&symbol) {
            return Some((*place, false));
        }
        let (slot, new) = if let Some(slot) = self.lent.iter().position(|lent| *lent == symbol) {
            (slot, false)
        } else {
            let slot = self.next % self.spare.len().max(1);
            self.next += 1;
            match self.lent.get_mut(slot) {
                Some(lent) => *lent = symbol,
                None => self.lent.push(symbol),
            }
            (slot, true)
        };
        self.spare.get(slot).map(|code| {
            (
                Place {
                    code: *code,
                    shift: false,
                },
                new,
            )
        })
    }
}

/// The X symbol of a character: Latin-1 as it is, the rest in the Unicode range.
fn symbol(c: char) -> u32 {
    match u32::from(c) {
        code @ (0x20..=0x7e | 0xa0..=0xff) => code,
        code => 0x0100_0000 + code,
    }
}

/// The X symbol of a key.
fn key_symbol(key: Key) -> u32 {
    match key {
        Key::Char(c) => symbol(c),
        Key::F(n) => 0xffbd + u32::from(n.clamp(1, 12)),
        Key::Enter => 0xff0d,
        Key::Tab => 0xff09,
        Key::Esc => 0xff1b,
        Key::Backspace => 0xff08,
        Key::Delete => 0xffff,
        Key::Insert => 0xff63,
        Key::Home => 0xff50,
        Key::End => 0xff57,
        Key::PageUp => 0xff55,
        Key::PageDown => 0xff56,
        Key::Left => 0xff51,
        Key::Up => 0xff52,
        Key::Right => 0xff53,
        Key::Down => 0xff54,
    }
}

/// One event of a device: its X type and the key or button.
fn device(conn: &RustConnection, kind: u8, detail: u8) {
    // A lost connection shows as the display's end; an input into it is dropped.
    conn.xtest_fake_input(kind, detail, 0, 0, 0, 0, 0).ok();
}

fn hold(conn: &RustConnection, keyboard: &mut Keyboard, mods: Mods, down: bool) {
    let kind = if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT };
    let keys = [(mods.ctrl, CTRL), (mods.alt, ALT), (mods.shift, SHIFT)];
    for (_, symbol) in keys.into_iter().filter(|(held, _)| *held) {
        if let Some((place, _)) = keyboard.place(symbol) {
            device(conn, kind, place.code);
        }
    }
}

pub(crate) fn point(conn: &RustConnection, root: u32, (x, y): (u16, u16)) {
    let at = |v: u16| i16::try_from(v).unwrap_or(i16::MAX);
    conn.xtest_fake_input(MOTION_NOTIFY_EVENT, 0, 0, root, at(x), at(y), 0)
        .ok();
    conn.flush().ok();
}

pub(crate) fn button(conn: &RustConnection, keyboard: &mut Keyboard, button: Button, down: bool, mods: Mods) {
    let number = match button {
        Button::Left => 1,
        Button::Middle => 2,
        Button::Right => 3,
    };
    hold(conn, keyboard, mods, true);
    device(
        conn,
        if down { BUTTON_PRESS_EVENT } else { BUTTON_RELEASE_EVENT },
        number,
    );
    hold(conn, keyboard, mods, false);
    conn.flush().ok();
}

/// Turns the wheel by steps: a positive number is right or down.
pub(crate) fn wheel(conn: &RustConnection, keyboard: &mut Keyboard, (right, down): (i32, i32), mods: Mods) {
    let axis = |steps: i32, back: u8, on: u8| {
        for _ in 0..steps.unsigned_abs().min(20) {
            let number = if steps.is_negative() { back } else { on };
            device(conn, BUTTON_PRESS_EVENT, number);
            device(conn, BUTTON_RELEASE_EVENT, number);
        }
    };
    hold(conn, keyboard, mods, true);
    axis(down, 4, 5);
    axis(right, 6, 7);
    hold(conn, keyboard, mods, false);
    conn.flush().ok();
}

pub(crate) fn key(conn: &RustConnection, keyboard: &mut Keyboard, key: Key, mods: Mods) {
    let Some((place, new)) = keyboard.place(key_symbol(key)) else {
        return;
    };
    if new {
        conn.change_keyboard_mapping(1, place.code, 2, &[key_symbol(key), key_symbol(key)])
            .ok();
    }
    let mods = Mods {
        // A character says itself whether it needs Shift; with Ctrl or Alt the held Shift counts (Ctrl+Shift+T).
        shift: place.shift || (mods.shift && (mods.ctrl || mods.alt || !matches!(key, Key::Char(_)))),
        ..mods
    };
    hold(conn, keyboard, mods, true);
    device(conn, KEY_PRESS_EVENT, place.code);
    device(conn, KEY_RELEASE_EVENT, place.code);
    hold(conn, keyboard, mods, false);
    conn.flush().ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two keys (a/A and 1/!) and nine unused ones.
    fn keyboard() -> Keyboard {
        let mut rows = vec![vec![0x61, 0x41], vec![0x31, 0x21]];
        rows.extend(vec![vec![0, 0]; 9]);
        Keyboard::from_rows(8, rows.iter().map(Vec::as_slice))
    }

    #[test]
    fn a_character_of_the_keyboard_knows_its_key_and_shift() {
        let mut keys = keyboard();
        assert_eq!(keys.place(symbol('A')), Some((Place { code: 8, shift: true }, false)));
        assert_eq!(keys.place(symbol('1')), Some((Place { code: 9, shift: false }, false)));
    }

    #[test]
    fn other_characters_get_a_spare_key_and_keep_it() {
        let mut keys = keyboard();
        let first = keys.place(symbol('é')).unwrap();
        assert_eq!(first, (Place { code: 10, shift: false }, true));
        assert_eq!(
            keys.place(symbol('é')).unwrap(),
            (first.0, false),
            "the second time it is there"
        );
        assert!(keys.place(symbol('ñ')).unwrap().1);
        assert!(!keys.place(symbol('é')).unwrap().1, "each has a key of its own");
        for c in "€日本語ãõç".chars() {
            assert!(keys.place(symbol(c)).unwrap().1);
        }
        assert!(
            keys.place(symbol('é')).unwrap().1,
            "its key went to another after eight"
        );
    }

    #[test]
    fn symbols_follow_the_x_tables() {
        assert_eq!(symbol('é'), 0xe9);
        assert_eq!(symbol('€'), 0x0100_20ac);
        assert_eq!(key_symbol(Key::F(12)), 0xffc9);
    }
}
