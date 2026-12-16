//! What one burst of terminal input means. Windows delivers a pasted block as key presses, one per character, with each
//! newline as an Enter; an Enter submits the prompt, so a paste with a newline in it would send its first line. Two
//! shapes are a paste:
//! - the bracketed-paste markers (the Escape key, then `[200~` ... the Escape key, then `[201~`) arrive as key presses too:
//!   everything between them is one paste, newlines kept, nothing submitted. The Escape key makes a marker: its characters
//!   typed on their own are text;
//! - a terminal that sends no markers: a burst of text keys with a line end in it is one paste, its line ends kept and a
//!   trailing one too (it is not submitted, as on unix). An Enter by itself is a typed key and submits.
//!
//! Inside a paste the keys that are not text (an Escape, a control or Alt chord, an arrow) are dropped: they are not run.
//!
//! A line end is one newline whatever its bytes. On a `ConPTY` a CR arrives as an Enter key and an LF as an Enter key with
//! Control set (measured in the console trace of GitHub's Windows runner, `SPIDAIR_INPUT_TRACE=1`); a CR followed by an
//! LF is one newline (a CRLF), any other line end is one.
//! The reader that collects a burst is in [`super::inbox`] (non-unix only); this file is the pure rule, tested
//! everywhere.

use std::ops::Range;
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::keys::strip_altgr;

/// The bracketed-paste markers as the characters a terminal sends. The Escape key before them is part of the marker (see
/// [`marker_span`]); the characters alone are text.
const PASTE_START: &str = "[200~";
const PASTE_END: &str = "[201~";

/// How long a bracketed paste may stay open, from its start marker, before its burst ends with the text it has. A paste
/// whose end marker does not come in time is cut here, so the reader does not wait on it forever.
pub(super) const PASTE_MAX_OPEN: Duration = Duration::from_secs(10);
/// The most events the burst of an open paste holds before it ends: a key press and its release per character, so about
/// 1 MB of text.
pub(super) const PASTE_MAX_EVENTS: usize = 1 << 21;

/// Whether the burst of an open paste ends now: it has been open for [`PASTE_MAX_OPEN`], or holds [`PASTE_MAX_EVENTS`]
/// events. The text it has is then one paste; the rest of the paste is read as a burst of its own.
pub(super) fn open_paste_is_full(open_for: Duration, events: usize) -> bool {
    open_for >= PASTE_MAX_OPEN || events >= PASTE_MAX_EVENTS
}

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

/// The paste text of a burst of plain keys, or `None` when the burst is not a paste. A paste is keys with a line end in it
/// and some text besides the line ends (see [`key_text`]); its trailing newline is kept in the text, not submitted. Focus and
/// resize events are the window's, not typing: they may come with a paste and do not end it. Any other event (a mouse
/// event) keeps the burst as events.
fn paste_of(burst: &[Event]) -> Option<String> {
    if burst.iter().any(|e| {
        !matches!(
            e,
            Event::Key(_) | Event::FocusGained | Event::FocusLost | Event::Resize(..)
        )
    }) {
        return None;
    }
    let text = key_text(burst);
    (text.contains('\n') && text.chars().any(|c| c != '\n')).then_some(text)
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
    out.push(Event::Paste(key_text(content)));
}

/// The events of a burst that are not keys (the window's focus and resize events, a mouse event), in order.
fn window_events(events: &[Event], out: &mut Vec<Event>) {
    out.extend(events.iter().filter(|e| !matches!(e, Event::Key(_))).cloned());
}

/// The text of the key presses of `events`: a character or a tab as itself, a line end as one `\n`. A CR (an Enter key,
/// or a `\r` character) is a line end; an LF (a `\n` character, or an Enter key with Control, which is what `ConPTY` sends)
/// is one too, except directly after a CR, where the pair is one line end. A key that is not text is not in the text: a
/// control or Alt chord (Ctrl+C, Alt+B), an Escape, an arrow, a control character. `AltGr` is text (see [`strip_altgr`]).
fn key_text(events: &[Event]) -> String {
    let mut text = String::new();
    let mut after_cr = false;
    for event in events {
        let Some(code) = press_code(event) else {
            continue;
        };
        let Event::Key(key) = event else {
            continue;
        };
        let key = strip_altgr(*key);
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.modifiers.contains(KeyModifiers::ALT) {
            after_cr = false;
            continue;
        }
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
            continue;
        }
        match code {
            KeyCode::Tab => text.push('\t'),
            KeyCode::Char(c) if !c.is_control() => text.push(c),
            _ => {}
        }
    }
    text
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

/// The index range of the first occurrence of `marker` in `events`: the Escape key, then its characters as key presses.
/// The releases between its keys, and the release of its last key, are in the range. Without the Escape key the characters
/// are text, so a paste of the literal `[200~` is kept.
fn marker_span(events: &[Event], marker: &str) -> Option<Range<usize>> {
    let presses: Vec<(usize, KeyCode)> = events
        .iter()
        .enumerate()
        .filter_map(|(i, e)| press_code(e).map(|code| (i, code)))
        .collect();
    let chars: Vec<KeyCode> = marker.chars().map(KeyCode::Char).collect();
    (0..presses.len()).find_map(|p| {
        if presses[p].1 != KeyCode::Esc {
            return None;
        }
        let keys = presses.get(p + 1..p + 1 + chars.len())?;
        if !keys.iter().map(|(_, code)| code).eq(chars.iter()) {
            return None;
        }
        let last = keys[chars.len() - 1].0;
        let end = events[last + 1..].iter().take_while(|e| is_release(e)).count() + last + 1;
        Some(presses[p].0..end)
    })
}

/// Whether the last key presses of `events` are the Escape key and the characters of `marker`.
fn ends_with_marker(events: &[Event], marker: &str) -> bool {
    let mut last = events.iter().rev().filter_map(press_code);
    marker.chars().rev().all(|c| last.next() == Some(KeyCode::Char(c))) && last.next() == Some(KeyCode::Esc)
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

    /// The key presses and releases of `text` typed with `AltGr`: each symbol carries Control and Alt, as Windows reports it
    /// (letters are typed without `AltGr`; an LF and a CR are Enter keys, as in `typed`).
    fn typed_with_altgr(text: &str) -> Vec<Event> {
        typed(text)
            .into_iter()
            .map(|event| match event {
                Event::Key(key) if matches!(key.code, KeyCode::Char(c) if !c.is_ascii_alphabetic()) => Event::Key(
                    KeyEvent::new_with_kind(key.code, KeyModifiers::CONTROL | KeyModifiers::ALT, key.kind),
                ),
                event => event,
            })
            .collect()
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

    /// A line typed with its Enter in the same burst is a paste that stays unsent: a trailing newline is text, not a submit,
    /// as on unix (a machine-speed burst cannot tell a typed Enter from a pasted newline).
    #[test]
    fn a_line_typed_with_its_enter_in_one_burst_is_a_paste_that_stays_unsent() {
        assert_eq!(
            paste_of(&typed("/restart C:\\spidair.exe\n")).as_deref(),
            Some("/restart C:\\spidair.exe\n")
        );
    }

    /// A single line whose newline is its last key is one paste with that newline kept (the F2 shape: one line copied with
    /// its trailing newline).
    #[test]
    fn a_single_line_with_a_trailing_newline_is_one_paste() {
        assert_eq!(paste_of(&typed("line one\n")).as_deref(), Some("line one\n"));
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
    fn a_mouse_event_is_not_a_paste() {
        let mut mouse = typed("a\nb");
        mouse.push(Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(paste_of(&mouse), None);
    }

    /// A control chord or an arrow inside a paste is not run: it is dropped, and the text around it is the paste.
    #[test]
    fn a_control_chord_or_an_arrow_in_a_paste_is_dropped() {
        let mut chord = typed("a\nb");
        chord.push(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        )));
        assert_eq!(events(&chord), vec![Event::Paste("a\nb".into())]);
        let mut arrow = typed("a\nb");
        arrow.push(press(KeyCode::Left));
        assert_eq!(events(&arrow), vec![Event::Paste("a\nb".into())]);
    }

    /// A pasted ESC or Ctrl+C (a raw log, a herdr `send-text`) gives one paste and no Escape or Ctrl+C event: nothing the
    /// paste holds runs as a key.
    #[test]
    fn an_escape_or_ctrl_c_in_a_paste_gives_no_key_event() {
        let mut burst = typed("a\x1b\nb");
        burst.insert(
            burst.len() - 2,
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                KeyEventKind::Press,
            )),
        );
        assert_eq!(events(&burst), vec![Event::Paste("a\nb".into())]);
    }

    /// `AltGr` types `@ { } [ ] \ €` as Control and Alt with the character: a paste of such code is one paste, and its
    /// characters are text, not chords.
    #[test]
    fn an_altgr_paste_with_braces_is_one_paste() {
        assert_eq!(
            events(&typed_with_altgr("a{\nb}\n[c]")),
            vec![Event::Paste("a{\nb}\n[c]".into())]
        );
    }

    /// `AltGr` characters typed on their own (no line end in the burst) are keys, and each one is typed: none is a chord.
    #[test]
    fn altgr_characters_on_their_own_are_keys() {
        assert_eq!(paste_of(&typed_with_altgr("@{[]}\\€")), None);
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

    /// The bracketed-paste characters typed without their Escape key are text: a paste of the literal `[200~` keeps them.
    #[test]
    fn literal_paste_markers_without_an_escape_key_are_text() {
        assert_eq!(
            events(&typed("[200~a\nb[201~")),
            vec![Event::Paste("[200~a\nb[201~".into())]
        );
    }

    /// Keys outside the markers are keys as they were typed; the paste between them is one paste.
    #[test]
    fn keys_around_a_paste_stay_keys() {
        let burst = typed("ab\x1b[200~x\ny\x1b[201~cd");
        let expected = [typed("ab"), vec![Event::Paste("x\ny".into())], typed("cd")].concat();
        assert_eq!(events(&burst), expected);
    }

    /// An open paste ends with its time or its event count, whichever comes first; a shorter one stays open.
    #[test]
    fn an_open_paste_ends_at_its_time_or_event_cap() {
        assert!(!open_paste_is_full(Duration::from_secs(9), 10));
        assert!(open_paste_is_full(PASTE_MAX_OPEN, 10));
        assert!(open_paste_is_full(Duration::from_secs(1), PASTE_MAX_EVENTS));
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
