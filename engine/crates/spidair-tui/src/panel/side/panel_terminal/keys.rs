//! The bytes a key press sends to the shell: what a terminal sends for it (xterm's encodings, with the modifier
//! parameter on the cursor, edit and function keys, and the cursor keys' application form when the shell asks for it).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Ctrl+C as the `win32-input-mode` key record `ConPTY` reads (`ESC [ Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`): virtual key C, scan code
/// 46, character 3, left Ctrl held, then released. `ConPTY` turns it into a Ctrl+C key event of the console. On the Windows host
/// check a raw 0x03 did not interrupt a job of a shell started by a process in a new process group (the CI test runner's
/// symptom), while this record did, most runs.
const WIN32_CTRL_C: &[u8] = b"\x1b[67;46;3;1;8;1_\x1b[67;46;3;0;8;1_";

/// The bytes `key` sends to the shell. `application_cursor` is the shell's DECCKM mode (its cursor keys are `ESC O x`).
/// Empty for a key a terminal sends nothing for (a lock key, a bare modifier).
#[must_use]
pub(super) fn encode(key: KeyEvent, application_cursor: bool) -> Vec<u8> {
    let mods = key.modifiers;
    let param = modifier_param(mods);
    let bytes: Vec<u8> = match key.code {
        KeyCode::Char('c' | 'C') if cfg!(windows) && mods.contains(KeyModifiers::CONTROL) => WIN32_CTRL_C.to_vec(),
        KeyCode::Char(c) if mods.contains(KeyModifiers::CONTROL) => {
            control_byte(c).map_or_else(|| c.to_string().into_bytes(), |byte| vec![byte])
        }
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter => b"\r".to_vec(),
        KeyCode::Tab if mods.contains(KeyModifiers::SHIFT) => b"\x1b[Z".to_vec(),
        KeyCode::Tab => b"\t".to_vec(),
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Backspace if mods.contains(KeyModifiers::CONTROL) => vec![0x08],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => cursor_key(b'A', param, application_cursor),
        KeyCode::Down => cursor_key(b'B', param, application_cursor),
        KeyCode::Right => cursor_key(b'C', param, application_cursor),
        KeyCode::Left => cursor_key(b'D', param, application_cursor),
        KeyCode::Home => cursor_key(b'H', param, application_cursor),
        KeyCode::End => cursor_key(b'F', param, application_cursor),
        KeyCode::Insert => tilde_key(2, param),
        KeyCode::Delete => tilde_key(3, param),
        KeyCode::PageUp => tilde_key(5, param),
        KeyCode::PageDown => tilde_key(6, param),
        KeyCode::F(n @ 1..=4) => {
            let letter = b"PQRS"[usize::from(n - 1)];
            match param {
                Some(m) => format!("\x1b[1;{m}{}", char::from(letter)).into_bytes(),
                None => format!("\x1bO{}", char::from(letter)).into_bytes(),
            }
        }
        KeyCode::F(n) => match function_code(n) {
            Some(code) => tilde_key(code, param),
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    // Alt sends ESC before a character, a backspace, a tab or enter; the cursor and function keys carry it in their
    // modifier parameter instead.
    let alt_prefixed = matches!(
        key.code,
        KeyCode::Char(_) | KeyCode::Enter | KeyCode::Tab | KeyCode::Backspace | KeyCode::Esc
    ) && mods.contains(KeyModifiers::ALT);
    if alt_prefixed {
        let mut prefixed = vec![0x1b];
        prefixed.extend(bytes);
        prefixed
    } else {
        bytes
    }
}

/// xterm's modifier parameter: 1 + shift (1) + alt (2) + ctrl (4), `None` when no modifier is held.
fn modifier_param(mods: KeyModifiers) -> Option<u8> {
    let mut m = 1;
    if mods.contains(KeyModifiers::SHIFT) {
        m += 1;
    }
    if mods.contains(KeyModifiers::ALT) {
        m += 2;
    }
    if mods.contains(KeyModifiers::CONTROL) {
        m += 4;
    }
    (m > 1).then_some(m)
}

/// The byte a control chord sends for `c`: `ctrl+a` is 0x01 and so on; `None` for a character with no control code.
fn control_byte(c: char) -> Option<u8> {
    let lower = c.to_ascii_lowercase();
    Some(match lower {
        'a'..='z' => lower as u8 - b'a' + 1,
        ' ' | '@' => 0,
        '[' => 0x1b,
        '\\' => 0x1c,
        ']' => 0x1d,
        '^' => 0x1e,
        '_' => 0x1f,
        '?' => 0x7f,
        _ => return None,
    })
}

/// A cursor or home/end key: `ESC [ x`, `ESC O x` in application mode, `ESC [ 1 ; m x` with a modifier.
fn cursor_key(letter: u8, param: Option<u8>, application_cursor: bool) -> Vec<u8> {
    let letter = char::from(letter);
    match param {
        Some(m) => format!("\x1b[1;{m}{letter}"),
        None if application_cursor => format!("\x1bO{letter}"),
        None => format!("\x1b[{letter}"),
    }
    .into_bytes()
}

/// An edit or function key with a `~` code: `ESC [ n ~`, `ESC [ n ; m ~` with a modifier.
fn tilde_key(code: u8, param: Option<u8>) -> Vec<u8> {
    match param {
        Some(m) => format!("\x1b[{code};{m}~"),
        None => format!("\x1b[{code}~"),
    }
    .into_bytes()
}

/// The `~` code of function key `n` (F5 to F12; F1 to F4 are not `~` keys).
fn function_code(n: u8) -> Option<u8> {
    Some(match n {
        5 => 15,
        6 => 17,
        7 => 18,
        8 => 19,
        9 => 20,
        10 => 21,
        11 => 23,
        12 => 24,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn plain_text_and_enter_are_sent_as_typed() {
        assert_eq!(
            encode(key(KeyCode::Char('é'), KeyModifiers::NONE), false),
            "é".as_bytes()
        );
        assert_eq!(encode(key(KeyCode::Enter, KeyModifiers::NONE), false), b"\r");
        assert_eq!(encode(key(KeyCode::Backspace, KeyModifiers::NONE), false), [0x7f]);
    }

    #[test]
    fn control_letters_are_control_codes() {
        // Windows sends ctrl+c as the console's key record (see `WIN32_CTRL_C`); elsewhere it is the raw byte.
        let ctrl_c: &[u8] = if cfg!(windows) { WIN32_CTRL_C } else { &[0x03] };
        assert_eq!(encode(key(KeyCode::Char('c'), KeyModifiers::CONTROL), false), ctrl_c);
        assert_eq!(encode(key(KeyCode::Char('['), KeyModifiers::CONTROL), false), [0x1b]);
        assert_eq!(encode(key(KeyCode::Char('\\'), KeyModifiers::CONTROL), false), [0x1c]);
    }

    #[test]
    fn alt_prefixes_escape() {
        assert_eq!(encode(key(KeyCode::Char('x'), KeyModifiers::ALT), false), b"\x1bx");
    }

    #[test]
    fn cursor_keys_follow_the_shell_mode_and_modifiers() {
        assert_eq!(encode(key(KeyCode::Up, KeyModifiers::NONE), false), b"\x1b[A");
        assert_eq!(encode(key(KeyCode::Up, KeyModifiers::NONE), true), b"\x1bOA");
        assert_eq!(encode(key(KeyCode::Left, KeyModifiers::CONTROL), false), b"\x1b[1;5D");
        assert_eq!(encode(key(KeyCode::Right, KeyModifiers::ALT), true), b"\x1b[1;3C");
    }

    #[test]
    fn edit_and_function_keys_use_their_codes() {
        assert_eq!(encode(key(KeyCode::Delete, KeyModifiers::NONE), false), b"\x1b[3~");
        assert_eq!(encode(key(KeyCode::PageUp, KeyModifiers::NONE), false), b"\x1b[5~");
        assert_eq!(encode(key(KeyCode::F(1), KeyModifiers::NONE), false), b"\x1bOP");
        assert_eq!(encode(key(KeyCode::F(5), KeyModifiers::NONE), false), b"\x1b[15~");
        assert_eq!(encode(key(KeyCode::F(12), KeyModifiers::SHIFT), false), b"\x1b[24;2~");
        assert_eq!(encode(key(KeyCode::F(13), KeyModifiers::NONE), false), b"");
    }

    #[test]
    fn lock_and_modifier_keys_send_nothing() {
        assert_eq!(encode(key(KeyCode::CapsLock, KeyModifiers::NONE), false), b"");
    }
}
