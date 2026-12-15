//! What one burst of terminal input means. Windows delivers a pasted block as key presses, one per character, with each
//! newline as an Enter; an Enter submits the prompt, so a paste with a newline in it would send its first line. A burst
//! of text keys with a newline before its last key is therefore one paste, as the terminal sends a bracketed paste on
//! unix. A line typed with its Enter in the same burst (a write of `/restart x\r`) ends on its Enter and still submits.
//! The reader that collects a burst is in [`super::inbox`] (non-unix only); this file is the pure rule, tested
//! everywhere.

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

/// The paste text of a burst of terminal events, or `None` when the burst is not a paste. A paste is only keys (text,
/// Enter, Tab; Shift allowed) and has a newline before its last key (trailing newlines are kept in the text, not
/// submitted). Key releases are dropped from the text (the app ignores them). Focus and resize events are the window's,
/// not typing: they may come with a paste and do not end it (the caller keeps them). Any other key, a control or alt
/// chord, or a mouse event keeps the burst as events.
pub(super) fn paste_of(burst: &[Event]) -> Option<String> {
    let mut text = String::new();
    for event in burst {
        let key = match event {
            Event::Key(key) => key,
            Event::FocusGained | Event::FocusLost | Event::Resize(..) => continue,
            _ => return None,
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
            return None;
        }
        match key.code {
            KeyCode::Char('\r' | '\n') | KeyCode::Enter => text.push('\n'),
            KeyCode::Tab => text.push('\t'),
            KeyCode::Char(c) => text.push(c),
            _ => return None,
        }
    }
    text.trim_end_matches('\n').contains('\n').then_some(text)
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Press))
    }

    fn release(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Release))
    }

    /// Key presses and releases as Windows sends them for the characters of `text` (a newline is Enter).
    fn typed(text: &str) -> Vec<Event> {
        let mut events = Vec::new();
        for c in text.chars() {
            let code = if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) };
            events.push(press(code));
            events.push(release(code));
        }
        events
    }

    /// A pasted block of several lines is one paste, its newlines kept: the first line is not submitted.
    #[test]
    fn a_pasted_block_with_newlines_is_one_paste() {
        let pasted = typed("first line\nsecond line\nthird");
        assert_eq!(paste_of(&pasted).as_deref(), Some("first line\nsecond line\nthird"));
    }

    /// A paste may end on a newline: it is one prompt with that newline in it, and nothing is submitted.
    #[test]
    fn a_paste_ending_in_a_newline_is_one_paste() {
        assert_eq!(paste_of(&typed("a\nb\n")).as_deref(), Some("a\nb\n"));
    }

    /// A carriage return (a CRLF clipboard) is a newline too, and a CRLF is one newline.
    #[test]
    fn a_carriage_return_is_a_newline() {
        let mut events = typed("a");
        events.push(press(KeyCode::Char('\r')));
        events.push(press(KeyCode::Char('\n')));
        events.extend(typed("b"));
        assert_eq!(paste_of(&events).as_deref(), Some("a\n\nb"));
    }

    /// A line typed with its Enter in the same burst submits as a typed line does: the Enter is its last key.
    #[test]
    fn a_line_typed_with_its_enter_in_one_burst_is_not_a_paste() {
        assert_eq!(paste_of(&typed("/restart C:\\spidair.exe\n")), None);
    }

    /// Text typed in one burst with no newline stays keys: nothing is submitted by it, so it is not a paste.
    #[test]
    fn text_without_a_newline_is_not_a_paste() {
        assert_eq!(paste_of(&typed("no newline here")), None);
    }

    /// A lone Enter, or Enters only, stay keys: each one submits, as a typed Enter does.
    #[test]
    fn enter_alone_is_not_a_paste() {
        assert_eq!(paste_of(&typed("\n")), None);
        assert_eq!(paste_of(&typed("\n\n")), None);
    }

    /// A control chord, an arrow or a mouse event in the burst keeps the burst as events, so the app sees the key.
    #[test]
    fn a_chord_or_a_mouse_event_is_not_a_paste() {
        let mut events = typed("a\nb");
        events.push(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        )));
        assert_eq!(paste_of(&events), None);
        let mut arrow = typed("a\nb");
        arrow.push(press(KeyCode::Left));
        assert_eq!(paste_of(&arrow), None);
        let mut mouse = typed("a\nb");
        mouse.push(Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(paste_of(&mouse), None);
    }

    /// The console queues a focus or resize event before the keys of a paste when the window changes (the start of the
    /// engine is one): the paste is still one paste.
    #[test]
    fn a_focus_or_resize_event_does_not_stop_a_paste() {
        let mut events = vec![Event::FocusGained, Event::Resize(120, 40)];
        events.extend(typed("a\nb"));
        events.push(Event::FocusLost);
        assert_eq!(paste_of(&events).as_deref(), Some("a\nb"));
    }

    /// Shift is part of typing a capital letter or a symbol, so it does not stop a paste.
    #[test]
    fn shift_is_part_of_the_text() {
        let events = vec![
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('A'),
                KeyModifiers::SHIFT,
                KeyEventKind::Press,
            )),
            press(KeyCode::Enter),
            press(KeyCode::Char('b')),
        ];
        assert_eq!(paste_of(&events).as_deref(), Some("A\nb"));
    }
}
