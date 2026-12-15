//! What one burst of terminal input means. Windows delivers a pasted block as key presses, one per character, with each
//! newline as an Enter; an Enter submits the prompt, so a paste with a newline in it would send its first line. Two
//! shapes are a paste:
//! - the bracketed-paste markers (`ESC [ 200 ~` ... `ESC [ 201 ~`) arrive as key presses too (the console sends the
//!   escape as the Escape key): everything between them is one paste, newlines kept, nothing submitted;
//! - a terminal that sends no markers: a burst of text keys with a newline before its last key is one paste, as the
//!   terminal sends a bracketed paste on unix. A line typed with its Enter in the same burst (a write of `/restart x\r`)
//!   ends on its Enter and still submits.
//!
//! A line end is one newline whatever its bytes. On a `ConPTY` a CR arrives as an Enter key and an LF as an Enter key with
//! Control set (measured in the console trace of GitHub's Windows runner, `SPIDAIR_INPUT_TRACE=1`); a CR followed by an
//! LF is one newline (a CRLF), any other line end is one.
//! The reader that collects a burst is in [`super::inbox`] (non-unix only); this file is the pure rule, tested
//! everywhere.

use std::ops::Range;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

/// The bracketed-paste markers as the characters a terminal sends. The escape before them is not in the marker: the
/// Escape key may not come through (see [`marker_span`]).
const PASTE_START: &str = "[200~";
const PASTE_END: &str = "[201~";

/// The events of a burst as the app takes them. A bracketed paste (the text between its markers) is one `Event::Paste`
/// with its newlines kept and nothing submitted; a plain burst that is a paste by its keys (see [`paste_of`]) is one
/// too. Any other event is kept as it is, in order. The markers themselves are not events: a stray end marker is dropped
/// with its keys.
pub(super) fn events(burst: &[Event]) -> Vec<Event> {
    let mut out = Vec::with_capacity(burst.len());
    let mut rest = burst;
    while let Some((marker, is_start)) = first_marker(rest) {
        plain(&rest[..marker.start], &mut out);
        let after_marker = &rest[marker.end..];
        if !is_start {
            // An end marker whose start came in an earlier burst (that burst ended in the paste): dropped.
            rest = after_marker;
            continue;
        }
        // The paste ends at its end marker; without one (the burst ended in the paste) it is the rest of the burst.
        let (content, after) = match marker_span(after_marker, PASTE_END) {
            Some(end) => (&after_marker[..end.start], &after_marker[end.end..]),
            None => (after_marker, &after_marker[after_marker.len()..]),
        };
        paste(content, &mut out);
        rest = after;
    }
    plain(rest, &mut out);
    out
}

/// Whether a bracketed paste is open after the last event of `burst`: its start marker has come and its end marker has
/// not. `open` is the state before that event. The reader asks after each event, so the check costs the marker's keys
/// and not the length of the burst.
pub(super) fn paste_open_after(open: bool, burst: &[Event]) -> bool {
    if open {
        !ends_with_marker(burst, PASTE_END)
    } else {
        ends_with_marker(burst, PASTE_START)
    }
}

/// The paste text of a burst of plain keys, or `None` when the burst is not a paste. A paste is only keys (text, Enter,
/// Tab; Shift allowed) and has a newline before its last key (trailing newlines are kept in the text, not submitted).
/// Focus and resize events are the window's, not typing: they may come with a paste and do not end it. Any other event
/// (a mouse event), a control or alt chord, or any other key keeps the burst as events.
fn paste_of(burst: &[Event]) -> Option<String> {
    if burst.iter().any(|e| {
        !matches!(
            e,
            Event::Key(_) | Event::FocusGained | Event::FocusLost | Event::Resize(..)
        )
    }) {
        return None;
    }
    let (text, only_text) = key_text(burst);
    (only_text && text.trim_end_matches('\n').contains('\n')).then_some(text)
}

/// Events that are not a paste: a burst of plain keys that is one (see [`paste_of`]) becomes its window events and one
/// `Event::Paste`; anything else stays as its events.
fn plain(events: &[Event], out: &mut Vec<Event>) {
    match paste_of(events) {
        Some(text) => {
            window_events(events, out);
            out.push(Event::Paste(text));
        }
        None => out.extend(events.iter().cloned()),
    }
}

/// The text between a start and an end marker: one `Event::Paste`, its newlines kept. The keys that carry no text
/// (Escape, arrows, chords) are dropped: they are not in a paste, and nothing in it is submitted.
fn paste(content: &[Event], out: &mut Vec<Event>) {
    window_events(content, out);
    out.push(Event::Paste(key_text(content).0));
}

/// The events of a burst that are not keys (the window's focus and resize events, a mouse event), in order.
fn window_events(events: &[Event], out: &mut Vec<Event>) {
    out.extend(events.iter().filter(|e| !matches!(e, Event::Key(_))).cloned());
}

/// The text of the key presses of `events`: a character or a tab as itself, a line end as one `\n`. A CR (an Enter key,
/// or a `\r` character) is a line end; an LF (a `\n` character, or an Enter key with Control, which is what `ConPTY` sends)
/// is one too, except directly after a CR, where the pair is one line end. The flag is false when a key is not text (a
/// control or alt chord, Escape, an arrow); that key is not in the text.
fn key_text(events: &[Event]) -> (String, bool) {
    let mut text = String::new();
    let mut only_text = true;
    let mut after_cr = false;
    for event in events {
        let Some(code) = press_code(event) else {
            continue;
        };
        let Event::Key(key) = event else {
            continue;
        };
        if key.modifiers.contains(KeyModifiers::ALT) {
            only_text = false;
            after_cr = false;
            continue;
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let is_lf = code == KeyCode::Char('\n') || (code == KeyCode::Enter && control);
        let is_cr = code == KeyCode::Char('\r') || (code == KeyCode::Enter && !control);
        if is_lf && after_cr {
            after_cr = false;
            continue;
        }
        if is_lf || is_cr {
            text.push('\n');
            after_cr = is_cr;
            continue;
        }
        after_cr = false;
        if control {
            only_text = false;
            continue;
        }
        match code {
            KeyCode::Tab => text.push('\t'),
            KeyCode::Char(c) => text.push(c),
            _ => only_text = false,
        }
    }
    (text, only_text)
}

/// The key code of a key press (a release, and any other event, has none).
fn press_code(event: &Event) -> Option<KeyCode> {
    match event {
        Event::Key(key) if key.kind != KeyEventKind::Release => Some(key.code),
        _ => None,
    }
}

fn is_release(event: &Event) -> bool {
    matches!(event, Event::Key(key) if key.kind == KeyEventKind::Release)
}

/// The first bracketed-paste marker in `events`: its index range, and whether it is the start marker.
fn first_marker(events: &[Event]) -> Option<(Range<usize>, bool)> {
    match (marker_span(events, PASTE_START), marker_span(events, PASTE_END)) {
        (Some(start), Some(end)) if end.start < start.start => Some((end, false)),
        (Some(start), _) => Some((start, true)),
        (None, end) => end.map(|end| (end, false)),
    }
}

/// The index range of the first occurrence of `marker` in `events`: its characters as key presses, with an Escape key
/// before them when the terminal sent one. The releases between its keys, and the release of its last key, are in the
/// range.
fn marker_span(events: &[Event], marker: &str) -> Option<Range<usize>> {
    let presses: Vec<(usize, KeyCode)> = events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| press_code(e).map(|code| (i, code)))
        .collect();
    let chars: Vec<KeyCode> = marker.chars().map(KeyCode::Char).collect();
    (0..presses.len()).find_map(|p| {
        let first = if presses[p].1 == KeyCode::Esc { p + 1 } else { p };
        let keys = presses.get(first..first + chars.len())?;
        if !keys.iter().map(|(_, code)| code).eq(chars.iter()) {
            return None;
        }
        let last = keys[chars.len() - 1].0;
        let end = events[last + 1..].iter().take_while(|e| is_release(e)).count() + last + 1;
        Some(presses[p].0..end)
    })
}

/// Whether the last key presses of `events` are the characters of `marker`.
fn ends_with_marker(events: &[Event], marker: &str) -> bool {
    let mut last = events.iter().rev().filter_map(press_code);
    marker.chars().rev().all(|c| last.next() == Some(KeyCode::Char(c)))
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyEvent;

    use super::*;

    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Press))
    }

    /// Key presses and releases as a `ConPTY` sends them for the characters of `text`: a CR is an Enter key, an LF is an Enter
    /// key with Control set, an escape character is the Escape key.
    fn typed(text: &str) -> Vec<Event> {
        let mut events = Vec::new();
        for c in text.chars() {
            let event = match c {
                '\r' => press(KeyCode::Enter),
                '\n' => Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::CONTROL,
                    KeyEventKind::Press,
                )),
                '\u{1b}' => press(KeyCode::Esc),
                c => press(KeyCode::Char(c)),
            };
            let Event::Key(key) = &event else {
                unreachable!("typed makes key presses only")
            };
            let release = Event::Key(KeyEvent::new_with_kind(key.code, key.modifiers, KeyEventKind::Release));
            events.push(event);
            events.push(release);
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

    /// A CRLF line end (a clipboard's) is one newline: the CR and the LF are two newline keys in a row.
    #[test]
    fn a_crlf_line_end_is_one_newline() {
        let mut events = typed("a");
        events.push(press(KeyCode::Char('\r')));
        events.push(press(KeyCode::Char('\n')));
        events.extend(typed("b"));
        assert_eq!(paste_of(&events).as_deref(), Some("a\nb"));
    }

    /// A CRLF that `ConPTY` sends as an Enter key and an Enter key with Control is one newline, as a CRLF text in a plain
    /// burst is.
    #[test]
    fn a_crlf_burst_as_enter_keys_is_one_paste_of_three_lines() {
        assert_eq!(
            events(&typed("line one\r\nline two\r\nline three")),
            vec![Event::Paste("line one\nline two\nline three".into())]
        );
    }

    /// A blank line of an LF-only paste is a line end of its own: two LFs are two newlines, and the blank line stays.
    #[test]
    fn a_blank_line_in_an_lf_paste_is_kept() {
        assert_eq!(paste_of(&typed("a\n\nb")).as_deref(), Some("a\n\nb"));
    }

    /// A CRLF blank line keeps its blank line too: CR LF CR LF is two line ends.
    #[test]
    fn a_blank_line_in_a_crlf_paste_is_kept() {
        assert_eq!(paste_of(&typed("a\r\n\r\nb")).as_deref(), Some("a\n\nb"));
    }

    /// A lone carriage return is a newline.
    #[test]
    fn a_lone_carriage_return_is_a_newline() {
        let mut events = typed("a");
        events.push(press(KeyCode::Char('\r')));
        events.extend(typed("b"));
        assert_eq!(paste_of(&events).as_deref(), Some("a\nb"));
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

    /// The markers as key presses (the Escape key, then `[200~`): a paste between them is one `Event::Paste`, its CRLF
    /// line ends one newline each, and nothing in it is a key the app would submit on.
    #[test]
    fn a_bracketed_paste_with_crlf_is_one_paste_and_submits_nothing() {
        assert_eq!(
            events(&typed("\x1b[200~line one\r\nline two\r\nline three\x1b[201~")),
            vec![Event::Paste("line one\nline two\nline three".into())]
        );
    }

    /// A terminal whose Escape key record does not come through still marks its paste: the markers are their characters.
    #[test]
    fn markers_without_an_escape_key_still_mark_the_paste() {
        assert_eq!(events(&typed("[200~a\nb[201~")), vec![Event::Paste("a\nb".into())]);
    }

    /// Keys outside the markers are keys as they were typed; the paste between them is one paste.
    #[test]
    fn keys_around_a_paste_stay_keys() {
        let burst = typed("ab\x1b[200~x\ny\x1b[201~cd");
        let expected = [typed("ab"), vec![Event::Paste("x\ny".into())], typed("cd")].concat();
        assert_eq!(events(&burst), expected);
    }

    /// A paste whose end marker has not come (the burst ended in it) is the rest of the burst, one paste.
    #[test]
    fn an_unended_paste_is_one_paste() {
        assert_eq!(events(&typed("\x1b[200~a\nb")), vec![Event::Paste("a\nb".into())]);
    }

    /// An end marker with no start before it (its paste ended with an earlier burst) is dropped with its keys.
    #[test]
    fn a_stray_end_marker_is_dropped() {
        assert_eq!(events(&typed("x\x1b[201~y")), [typed("x"), typed("y")].concat());
    }

    /// The paste is open from its start marker's last key until its end marker's last key, as the reader sees the
    /// events one by one.
    #[test]
    fn a_paste_is_open_between_its_markers() {
        let burst = typed("\x1b[200~a\x1b[201~");
        let mut open = false;
        let states: Vec<bool> = (0..burst.len())
            .map(|i| {
                open = paste_open_after(open, &burst[..=i]);
                open
            })
            .collect();
        // The start marker is six key presses (Escape, [, 2, 0, 0, ~), two events each: its last press is event 10.
        assert!(states[10] && states[11], "open after the start marker: {states:?}");
        assert!(states[..10].iter().all(|open| !open), "closed before it: {states:?}");
        assert!(!states[states.len() - 1], "closed after the end marker: {states:?}");
    }
}
