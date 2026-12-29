//! What one read of terminal input means. Windows delivers a pasted block as key presses, one per character, with each
//! newline as an Enter; an Enter submits the prompt, so a paste with a newline in it would send its first line. Two
//! shapes are a paste:
//! - the bracketed-paste markers (the Escape key, then `[200~` ... the Escape key, then `[201~`) arrive as key presses too:
//!   everything between them is one paste, newlines kept, nothing submitted. The Escape key makes a marker: its characters
//!   typed on their own are text;
//! - a terminal that sends no markers: a read of text keys with a line end in it is a paste when a line before that end has
//!   [`PASTE_MIN_TEXT`] characters or more, when it has a CRLF and text (the Enter key types a CR alone), or when it follows a
//!   paste (see [`Joiner`]); without a line end it is one from [`LONG_TEXT`] characters on. Its line ends are kept and a trailing one too (it is not submitted, as on unix). Otherwise the
//!   read is typing: its Enter is a key and submits.
//!
//! Inside a paste the keys that are not text (an Escape, a control or Alt chord, an arrow) are dropped: they are not run.
//!
//! A line end is one newline whatever its bytes. On a `ConPTY` a CR arrives as an Enter key and an LF as an Enter key with
//! Control set (measured in the console trace of GitHub's Windows runner, `SPIDAIR_INPUT_TRACE=1`); a CR followed by an
//! LF is one newline (a CRLF), any other line end is one. The two halves can come in two reads: [`Joiner`] makes them one.
//! The reader that collects a read is in [`super::inbox`] (non-unix only); this file is the pure rule, tested everywhere.

use std::ops::Range;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};

use crate::keys::{altgr_text_key, panel_bound};

/// The bracketed-paste markers as the characters a terminal sends. The Escape key before them is part of the marker (see
/// [`marker_span`]); the characters alone are text.
const PASTE_START: &str = "[200~";
const PASTE_END: &str = "[201~";

/// The printable characters a line needs before its line end for the read to be a paste. A typed key reaches the reader in a
/// read of one to three characters (the UI loop reads about every 13 ms, so a fast typist's read holds one to three keys),
/// and the console does not say when each key came; so a line end after fewer characters is a typed Enter, which submits.
/// A line of a real paste (`single line` and its newline, one read) has more.
pub(super) const PASTE_MIN_TEXT: usize = 4;

/// The characters from which a read is a paste without a line end in it (minified code, a long URL): nobody types this many in one
/// read. As keys they would be applied one by one, and 100 KB of them kept the app busy for seconds after they were read.
const LONG_TEXT: usize = 1000;

/// A paste read with fewer printable characters than this is logged to `spidair.log` with its count (no key contents): the
/// field data of the work PC shows the typed reads that reach the rule hold at most three characters, so a paste this short
/// is worth a look.
const SHORT_PASTE_CHARS: usize = 12;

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

/// How long after a paste a read with a line end is still part of that paste. A terminal sends a paste in pieces: herdr
/// about 50 ms apart, and a split inside a paste 30 ms apart. A piece that starts with its newline has no text before that
/// newline, so the paste it belongs to is what makes it a paste. A read later than this is typing (see [`paste_of`]).
const PASTE_CONTINUES_FOR: Duration = Duration::from_millis(100);
/// How long after a paste a piece that no key types is still the paste's: the LF of a CRLF whose CR ended it, or a CRLF. Longer
/// than [`PASTE_CONTINUES_FOR`]: on a loaded machine the console handed an LF over 123 ms after its CR (GitHub run 51625163989),
/// and nothing is submitted by taking it as the paste's. It ends at all because a typed Ctrl+Enter (a newline) is the same key as
/// an LF. No key waits for it.
const LATE_LINE_END_FOR: Duration = Duration::from_secs(2);
/// How long a read that ends in a CR waits for the LF of a CRLF, when it comes within [`LATE_LINE_END_FOR`] of a paste. A loaded
/// machine handed the two over 43 and 51 ms apart (GitHub runs 51958672843 and 51925937596): the last piece of a paste, `o` and
/// a CRLF, was then read as a typed `o` and Enter, and sent the prompt. An Enter typed that soon after a paste submits this much later.
pub(super) const LATE_LF_FOR: Duration = Duration::from_millis(150);

/// How much longer than its usual gap a read waits for more, per key it holds. It is a little less than the time the console took to
/// hand over one key when it was asked for each record by itself: a stall of the sender in that time was never seen, and an Enter
/// sent in it was a line end of the text, so this wait takes no Enter that was not taken before.
const PATIENCE_PER_KEY: Duration = Duration::from_micros(250);
/// The longest such wait, and the most of them in one read together: a key held down after a paste is applied all the same.
const PATIENCE_AT_ONCE: Duration = Duration::from_millis(95);
const PATIENCE_IN_ALL: Duration = Duration::from_secs(1);

/// How much longer than its usual gap a read that holds `keys` key presses, and has waited for `waited` so far, waits for the
/// next one. Three typed keys are not waited for; a paste of some hundred characters whose sender stalls is one paste.
pub(super) fn patience(keys: usize, waited: Duration) -> Duration {
    let keys = u32::try_from(keys).unwrap_or(u32::MAX);
    PATIENCE_PER_KEY
        .saturating_mul(keys)
        .min(PATIENCE_IN_ALL)
        .saturating_sub(waited)
        .min(PATIENCE_AT_ONCE)
}

/// Joins the reads of the terminal input: what a read means depends on the paste the reads before it ended in. This is the one
/// place where the two halves of a CRLF that came in two reads become one line end (inside one read, `key_text` does it).
#[derive(Default)]
pub(super) struct Joiner {
    /// When the last read ended, if it was a paste.
    paste_ended: Option<Instant>,
    /// Whether that paste ended in the CR of a line end: its LF may be the first key of the next read.
    after_cr: bool,
}

impl Joiner {
    /// Whether a CR read now can be the last piece of a paste: its LF is then waited for (see [`LATE_LF_FOR`]).
    pub(super) fn may_continue(&self, now: Instant) -> bool {
        self.paste_ended
            .is_some_and(|ended| now.duration_since(ended) <= LATE_LINE_END_FOR)
    }

    /// The events of the read `burst` as the app takes them. `started` is when its first event was read; `now` gives the time
    /// once the read is judged.
    pub(super) fn join(
        &mut self,
        mut burst: Vec<Event>,
        started: Instant,
        now: impl FnOnce() -> Instant,
    ) -> Vec<Event> {
        let since = self.paste_ended.map(|ended| started.duration_since(ended));
        let late = since.is_some_and(|gap| gap <= LATE_LINE_END_FOR);
        let joined = late && self.after_cr && drop_split_lf(&mut burst);
        let after_paste = joined || since.is_some_and(|gap| gap <= PASTE_CONTINUES_FOR) || (late && has_crlf(&burst));
        let out = events(&burst, after_paste);
        if joined || out.iter().any(|event| matches!(event, Event::Paste(_))) {
            self.paste_ended = Some(now());
            self.after_cr = ends_in_cr(&burst);
        } else if has_press(&burst) {
            self.after_cr = false;
        }
        // A read with no key pressed in it (the release of the CR, a focus event) leaves the paste as it was, and one of text
        // may be the paste's next piece.
        out
    }
}

/// The events of a read as the app takes them. A bracketed paste (the text between its markers) is one `Event::Paste`
/// with its newlines kept and nothing submitted; a plain read that is a paste by its keys (see [`paste_of`]) is one too.
/// Any other event is kept as it is, in order. The markers themselves are not events: a stray end marker is dropped
/// with its keys. `after_paste` says that the read before this one was a paste within the reader's paste window.
pub(super) fn events(burst: &[Event], after_paste: bool) -> Vec<Event> {
    let mut out = Vec::with_capacity(burst.len());
    let mut pasted_before = after_paste;
    let mut rest = burst;
    while let Some((marker, is_start)) = first_marker(rest) {
        pasted_before = plain(&rest[..marker.start], &mut out, pasted_before);
        let after_marker = &rest[marker.end..];
        if !is_start {
            // An end marker whose start came in an earlier read (that read ended in the paste): dropped.
            rest = after_marker;
            continue;
        }
        // The paste ends at its end marker; without one (the read ended in the paste) it is the rest of the read.
        let (content, after) = match marker_span(after_marker, PASTE_END) {
            Some(end) => (&after_marker[..end.start], &after_marker[end.end..]),
            None => (after_marker, &after_marker[after_marker.len()..]),
        };
        paste(content, &mut out);
        pasted_before = true;
        rest = after;
    }
    plain(rest, &mut out, pasted_before);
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

/// The paste text of a read of plain keys, or `None` when it is not a paste. A read is a paste when it has a line end and
/// a line before its last line end has [`PASTE_MIN_TEXT`] characters, or it follows a paste (`after_paste`), or it has a CRLF
/// (see [`has_crlf`]) and text. Without a line end it is one from [`LONG_TEXT`] characters on. The text keeps its line ends, trailing one too: the newline is not submitted. Focus and resize events are the window's,
/// not typing: they may come with a paste and do not end it. Any other event (a mouse event) keeps the read as events.
fn paste_of(burst: &[Event], after_paste: bool) -> Option<String> {
    if burst.iter().any(|e| {
        !matches!(
            e,
            Event::Key(_) | Event::FocusGained | Event::FocusLost | Event::Resize(..)
        )
    }) {
        return None;
    }
    let text = key_text(burst);
    let Some((before_last_line_end, _)) = text.rsplit_once('\n') else {
        return (text.chars().count() >= LONG_TEXT).then_some(text);
    };
    let long_line = before_last_line_end
        .split('\n')
        .any(|line| line.chars().count() >= PASTE_MIN_TEXT);
    let sent_crlf = has_crlf(burst) && text.chars().any(|c| c != '\n');
    (long_line || after_paste || sent_crlf).then_some(text)
}

/// Events that are not a paste: a read of plain keys that is one (see [`paste_of`]) becomes its window events and one
/// `Event::Paste`; anything else stays as its events. Returns whether the events were a paste. A paste read with fewer than
/// [`SHORT_PASTE_CHARS`] printable characters is logged with its count.
fn plain(events: &[Event], out: &mut Vec<Event>, after_paste: bool) -> bool {
    if let Some(text) = paste_of(events, after_paste) {
        let printable = text.chars().filter(|c| *c != '\n').count();
        if printable < SHORT_PASTE_CHARS {
            spidair_types::log_line(&format!("input: short read taken as paste: {printable} chars"));
        }
        window_events(events, out);
        out.push(Event::Paste(text));
        true
    } else {
        out.extend(events.iter().cloned());
        false
    }
}

/// The text between a start and an end marker: one `Event::Paste`, its newlines kept. The keys that carry no text
/// (Escape, arrows, chords) are dropped: they are not in a paste, and nothing in it is submitted.
fn paste(content: &[Event], out: &mut Vec<Event>) {
    window_events(content, out);
    out.push(Event::Paste(key_text(content)));
}

/// The events of a read that are not keys (the window's focus and resize events, a mouse event), in order.
fn window_events(events: &[Event], out: &mut Vec<Event>) {
    out.extend(events.iter().filter(|e| !matches!(e, Event::Key(_))).cloned());
}

/// Whether the last key pressed in `burst` is the CR of a line end: an LF that starts the next read may be its other half.
pub(super) fn ends_in_cr(burst: &[Event]) -> bool {
    burst
        .iter()
        .rfind(|e| press_code(e).is_some())
        .is_some_and(|e| line_end(e) == Some(LineEnd::Cr))
}

/// Whether the last event of `burst` is a key press.
pub(super) fn ends_in_press(burst: &[Event]) -> bool {
    burst.last().is_some_and(|e| press_code(e).is_some())
}

/// Whether a key is pressed in `burst`.
fn has_press(burst: &[Event]) -> bool {
    burst.iter().any(|e| press_code(e).is_some())
}

/// Drops the LF (its press and its release) that is the first key of `burst`: the second half of a CRLF whose CR ended the read
/// of the paste before it. A `ConPTY` under load hands a paste over in reads cut anywhere, also between the two, and the pair
/// was two newlines then. Returns whether there was one.
fn drop_split_lf(burst: &mut Vec<Event>) -> bool {
    let Some(at) = burst.iter().position(|e| press_code(e).is_some()) else {
        return false;
    };
    if line_end(&burst[at]) != Some(LineEnd::Lf) {
        return false;
    }
    let lf = burst.remove(at);
    let released = burst.iter().skip(at).position(|e| is_release(e) && same_key(e, &lf));
    if let Some(after) = released {
        burst.remove(at + after);
    }
    true
}

/// Whether `burst` has a CRLF: the press of a CR directly followed by the press of an LF. The Enter key types a CR alone, so this
/// is a pasted (or sent) line end, also when the text before it came in an earlier read.
fn has_crlf(burst: &[Event]) -> bool {
    let mut after_cr = false;
    burst.iter().filter(|e| press_code(e).is_some()).any(|event| {
        let end = line_end(event);
        let pair = after_cr && end == Some(LineEnd::Lf);
        after_cr = end == Some(LineEnd::Cr);
        pair
    })
}

/// The two bytes of a line end as a `ConPTY` sends them: an Enter key, and an Enter key with Control.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineEnd {
    Cr,
    Lf,
}

fn line_end(event: &Event) -> Option<LineEnd> {
    let Event::Key(key) = event else {
        return None;
    };
    if key.modifiers.contains(KeyModifiers::ALT) {
        return None;
    }
    match key.code {
        KeyCode::Char('\n') => Some(LineEnd::Lf),
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::CONTROL) => Some(LineEnd::Lf),
        KeyCode::Char('\r') | KeyCode::Enter => Some(LineEnd::Cr),
        _ => None,
    }
}

fn same_key(a: &Event, b: &Event) -> bool {
    matches!((a, b), (Event::Key(a), Event::Key(b)) if a.code == b.code && a.modifiers == b.modifiers)
}

/// The text of the key presses of `events`: a character or a tab as itself, a line end as one `\n`. A CR (an Enter key,
/// or a `\r` character) is a line end; an LF (a `\n` character, or an Enter key with Control, which is what `ConPTY` sends)
/// is one too, except directly after a CR, where the pair is one line end. A key that is not text is not in the text: a
/// control or Alt chord (Ctrl+C, Alt+B), an Escape, an arrow, a control character. `AltGr` is text (see [`altgr_text_key`]): a burst is Windows input (the reader is non-unix only), so the Windows rule
/// applies on every platform.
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
        let key = altgr_text_key(*key, true, panel_bound(*key));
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

    /// The lines the log hook received. The hook is set once for this test binary (the first call wins; the engine's host sets
    /// its own in another binary), and the lines of the parallel tests are in it too: the tests look for their own counts.
    fn logged_lines() -> Vec<String> {
        static LINES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        static HOOK: std::sync::Once = std::sync::Once::new();
        HOOK.call_once(|| {
            spidair_types::set_log_hook(|line| {
                LINES
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(line.to_owned());
            });
        });
        LINES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The events of `reads`, each with the time after the read before it, through one [`Joiner`]. A read takes no time.
    fn joined(reads: &[(u64, Vec<Event>)]) -> Vec<Event> {
        let mut joiner = Joiner::default();
        let mut clock = Instant::now();
        let mut out = Vec::new();
        for (gap, read) in reads {
            clock += Duration::from_millis(*gap);
            out.extend(joiner.join(read.clone(), clock, || clock));
        }
        out.retain(|event| !is_release(event));
        out
    }

    fn pasted(text: &str) -> Event {
        Event::Paste(text.into())
    }

    /// The key presses of `text`, without their releases.
    fn presses(text: &str) -> Vec<Event> {
        typed(text).into_iter().filter(|event| !is_release(event)).collect()
    }

    /// The text of a paste of CRLF lines read in two bursts, for a cut at every key: one newline per line end, wherever the cut.
    #[test]
    fn a_crlf_cut_between_two_reads_of_a_paste_is_one_newline() {
        let keys = typed("line one\r\nline two\r\nline three\r\n");
        for cut in "line one".len() * 2 + 1..keys.len() {
            let text: String = joined(&[(0, keys[..cut].to_vec()), (30, keys[cut..].to_vec())])
                .into_iter()
                .map(|event| match event {
                    Event::Paste(text) => text,
                    Event::Key(KeyEvent {
                        code: KeyCode::Char(c), ..
                    }) => c.to_string(),
                    _ => "<key>".into(),
                })
                .collect();
            assert_eq!(text, "line one\nline two\nline three\n", "cut after {cut} events");
        }
    }

    /// The CR's press, its release, the LF's press, its release and the next line, each in a read of its own: one line break. A
    /// read that holds only a release does not end the wait for the LF.
    #[test]
    fn a_crlf_in_four_reads_is_one_newline() {
        let end = typed("\r\n");
        let first = [typed("line one"), vec![end[0].clone()]].concat();
        let mut reads = vec![(0, first)];
        reads.extend(end[1..].iter().map(|event| (123, vec![event.clone()])));
        reads.push((123, typed("two")));
        assert_eq!(joined(&reads), [vec![pasted("line one\n")], presses("two")].concat());
    }

    /// Two CRLF in a row, every half in a read of its own, are two line breaks: an LF that was joined is not a CR for the next one.
    #[test]
    fn two_crlf_in_a_row_cut_at_every_half_are_two_newlines() {
        let reads = [
            (0, typed("line one\r")),
            (30, typed("\n")),
            (30, typed("\r")),
            (30, typed("\n")),
        ];
        assert_eq!(joined(&reads), [pasted("line one\n"), pasted("\n")]);
        let lfs = [(0, typed("line one\r")), (30, typed("\n")), (30, typed("\n"))];
        assert_eq!(joined(&lfs), [pasted("line one\n"), pasted("\n")]);
    }

    /// The LF of a cut CRLF is waited for as long as [`LATE_LINE_END_FOR`]; after that, or after another key, it is a typed newline.
    #[test]
    fn a_newline_typed_later_or_after_another_key_is_kept() {
        let at = |gap| joined(&[(0, typed("line one\r")), (gap, typed("\n"))]);
        assert_eq!(at(2000), [pasted("line one\n")]);
        assert_eq!(at(2001), [vec![pasted("line one\n")], presses("\n")].concat());
        let after_key = [(0, typed("line one\r")), (200, typed("x")), (200, typed("\n"))];
        assert_eq!(
            joined(&after_key),
            [vec![pasted("line one\n")], presses("x\n")].concat()
        );
        // A paste that ended in an LF, or in text, waits for no LF.
        for paste in ["line one\n", "line one\ntwo"] {
            assert_eq!(
                joined(&[(0, typed(paste)), (200, typed("\n"))]),
                [vec![pasted(paste)], presses("\n")].concat()
            );
        }
    }

    /// An Enter is a line end of the paste for [`PASTE_CONTINUES_FOR`] after it; a later one is typed and submits.
    #[test]
    fn an_enter_after_the_paste_window_is_a_key() {
        let at = |gap| joined(&[(0, typed("line one\n")), (gap, typed("\r"))]);
        assert_eq!(at(100), [pasted("line one\n"), pasted("\n")]);
        assert_eq!(at(101), [vec![pasted("line one\n")], presses("\r")].concat());
    }

    /// The text that comes with a late LF is the paste's too: the line end after it does not submit.
    #[test]
    fn the_text_after_a_late_lf_is_still_the_paste() {
        let reads = [(0, typed("line one\r")), (123, typed("\ntwo")), (30, typed("\r"))];
        assert_eq!(
            joined(&reads),
            [vec![pasted("line one\n")], presses("two"), vec![pasted("\n")]].concat()
        );
    }

    /// A read with a CRLF and text in it is a paste by itself, also with few characters; a CRLF with no text, or with a chord only,
    /// and an Enter or an LF without its other half, are keys as before.
    #[test]
    fn a_crlf_with_text_is_a_paste() {
        assert_eq!(paste_of(&typed("\r\ntwo"), false).as_deref(), Some("\ntwo"));
        assert_eq!(paste_of(&typed("wo\r\n"), false).as_deref(), Some("wo\n"));
        assert_eq!(paste_of(&typed("wo\r\n\r\nx"), false).as_deref(), Some("wo\n\nx"));
        let mut chord = typed("\r\n");
        chord.push(Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert_eq!(paste_of(&chord, false), None);
        for typing in [
            "\r\n", "\r\n\r\n", "\rtwo", "\ntwo", "\n\rtwo", "a\rb\nc", "wo\r", "wo\n",
        ] {
            assert_eq!(paste_of(&typed(typing), false), None, "{typing:?}");
        }
    }

    /// A CRLF alone that comes late after a paste is its line end for [`LATE_LINE_END_FOR`], and keys after that.
    #[test]
    fn a_late_crlf_after_a_paste_is_its_line_end() {
        let at = |gap| joined(&[(0, typed("line one\r\nlast")), (gap, typed("\r\n"))]);
        assert_eq!(at(2000), [pasted("line one\nlast"), pasted("\n")]);
        assert_eq!(at(2001), [vec![pasted("line one\nlast")], presses("\r\n")].concat());
    }

    /// A line end of its own, or an LF after an LF, is not the half of a CRLF.
    #[test]
    fn an_lf_after_a_paste_that_ends_in_an_lf_is_kept() {
        assert!(!ends_in_cr(&typed("line one\n")), "an LF ended the paste");
        assert!(!ends_in_cr(&typed("line one")), "text ended the paste");
        assert!(ends_in_cr(&typed("line one\r")), "a CR and its release ended the paste");
        let mut cr = typed("\rline two");
        assert!(!drop_split_lf(&mut cr));
        assert_eq!(cr, typed("\rline two"), "a CR starts a line end of its own");
    }

    /// A paste read of 4 printable characters is logged with its count, and no key contents.
    #[test]
    fn a_short_paste_read_of_four_characters_is_logged_with_its_count() {
        logged_lines();
        assert!(matches!(events(&typed("abcd\n"), false).as_slice(), [Event::Paste(_)]));
        assert!(
            logged_lines()
                .iter()
                .any(|line| line == "input: short read taken as paste: 4 chars"),
            "the 4-character read is logged: {:?}",
            logged_lines()
        );
        assert!(
            logged_lines().iter().all(|line| !line.contains("abcd")),
            "no key contents in the log: {:?}",
            logged_lines()
        );
    }

    /// A paste read of 12 or more printable characters is not logged.
    #[test]
    fn a_paste_read_of_twelve_characters_is_not_logged() {
        logged_lines();
        assert!(matches!(
            events(&typed("abcdefghijkl\n"), false).as_slice(),
            [Event::Paste(_)]
        ));
        assert!(
            !logged_lines()
                .iter()
                .any(|line| line == "input: short read taken as paste: 12 chars"),
            "the 12-character paste is not logged"
        );
    }

    /// A pasted block of several lines is one paste, its newlines kept: the first line is not submitted.
    #[test]
    fn a_pasted_block_with_newlines_is_one_paste() {
        let pasted = typed("first line\nsecond line\nthird");
        assert_eq!(
            paste_of(&pasted, false).as_deref(),
            Some("first line\nsecond line\nthird")
        );
    }

    /// A paste may end on a newline: it is one prompt with that newline in it, and nothing is submitted.
    #[test]
    fn a_paste_ending_in_a_newline_is_one_paste() {
        assert_eq!(
            paste_of(&typed("first line\nsecond line\n"), false).as_deref(),
            Some("first line\nsecond line\n")
        );
    }

    /// A CRLF line end (a clipboard's) is one newline: the CR and the LF are two newline keys in a row.
    #[test]
    fn a_crlf_line_end_is_one_newline() {
        let mut events = typed("first line");
        events.push(press(KeyCode::Char('\r')));
        events.push(press(KeyCode::Char('\n')));
        events.extend(typed("second line"));
        assert_eq!(paste_of(&events, false).as_deref(), Some("first line\nsecond line"));
    }

    /// A CRLF that `ConPTY` sends as an Enter key and an Enter key with Control is one newline, as a CRLF text in a plain
    /// read is.
    #[test]
    fn a_crlf_burst_as_enter_keys_is_one_paste_of_three_lines() {
        assert_eq!(
            events(&typed("line one\r\nline two\r\nline three"), false),
            vec![Event::Paste("line one\nline two\nline three".into())]
        );
    }

    /// A blank line of an LF-only paste is a line end of its own: two LFs are two newlines, and the blank line stays.
    #[test]
    fn a_blank_line_in_an_lf_paste_is_kept() {
        assert_eq!(
            paste_of(&typed("first\n\nsecond"), false).as_deref(),
            Some("first\n\nsecond")
        );
    }

    /// A CRLF blank line keeps its blank line too: CR LF CR LF is two line ends.
    #[test]
    fn a_blank_line_in_a_crlf_paste_is_kept() {
        assert_eq!(
            paste_of(&typed("first\r\n\r\nsecond"), false).as_deref(),
            Some("first\n\nsecond")
        );
    }

    /// A lone carriage return is a newline.
    #[test]
    fn a_lone_carriage_return_is_a_newline() {
        let mut events = typed("first line");
        events.push(press(KeyCode::Char('\r')));
        events.extend(typed("second"));
        assert_eq!(paste_of(&events, false).as_deref(), Some("first line\nsecond"));
    }

    /// A line typed with its Enter in the same read is a paste that stays unsent: a trailing newline is text, not a submit,
    /// as on unix (a machine-speed read cannot tell a typed Enter from a pasted newline).
    #[test]
    fn a_line_typed_with_its_enter_in_one_burst_is_a_paste_that_stays_unsent() {
        assert_eq!(
            paste_of(&typed("/restart C:\\spidair.exe\n"), false).as_deref(),
            Some("/restart C:\\spidair.exe\n")
        );
    }

    /// A single line whose newline is its last key is one paste with that newline kept (the F2 shape: one line copied with
    /// its trailing newline).
    #[test]
    fn a_single_line_with_a_trailing_newline_is_one_paste() {
        assert_eq!(paste_of(&typed("line one\n"), false).as_deref(), Some("line one\n"));
    }

    /// A line copied with a CRLF, in one read of 12 characters, is one paste with its newline kept.
    #[test]
    fn a_single_line_with_a_crlf_in_one_read_is_one_paste() {
        assert_eq!(
            events(&typed("single line\r\n"), false),
            vec![Event::Paste("single line\n".into())]
        );
    }

    /// Typing two keys and an Enter in one read (the trace `00` then Enter, one read): the keys stay keys and the Enter
    /// submits, as a typed Enter does.
    #[test]
    fn two_typed_keys_and_an_enter_in_one_read_are_keys() {
        assert_eq!(events(&typed("00\r"), false), typed("00\r"));
    }

    /// One typed key and an Enter in one read (`0` then Enter): keys, and the Enter submits.
    #[test]
    fn one_typed_key_and_an_enter_in_one_read_are_keys() {
        assert_eq!(events(&typed("0\r"), false), typed("0\r"));
    }

    /// Three characters before the newline are typing; four are a paste (see [`PASTE_MIN_TEXT`]).
    #[test]
    fn three_characters_and_a_newline_are_keys_and_four_are_a_paste() {
        assert_eq!(paste_of(&typed("abc\n"), false), None);
        assert_eq!(paste_of(&typed("abcd\n"), false).as_deref(), Some("abcd\n"));
    }

    /// The read after a paste with a newline in it is the paste's piece: its newline stays a newline.
    #[test]
    fn a_newline_after_a_paste_stays_a_newline() {
        assert_eq!(events(&typed("\n"), true), vec![Event::Paste("\n".into())]);
        assert_eq!(events(&typed("\n"), false), typed("\n"));
    }

    /// Text without a newline after a paste is typing: only a line end continues the paste.
    #[test]
    fn text_without_a_newline_after_a_paste_is_keys() {
        assert_eq!(paste_of(&typed("line three"), true), None);
    }

    /// Text without a newline is not a paste: nothing is submitted by it, so it stays keys.
    #[test]
    fn text_without_a_newline_is_not_a_paste() {
        assert_eq!(paste_of(&typed("no newline here"), false), None);
    }

    /// A long text without a line end is a paste, and what is shorter stays keys.
    #[test]
    fn a_long_text_without_a_line_end_is_a_paste() {
        let long = "x".repeat(1000);
        assert_eq!(events(&typed(&long), false), [pasted(&long)]);
        let shorter = typed(&"x".repeat(999));
        assert_eq!(events(&shorter, false), shorter);
    }

    /// A lone Enter, or Enters only, stay keys: each one submits, as a typed Enter does.
    #[test]
    fn enter_alone_is_not_a_paste() {
        assert_eq!(paste_of(&typed("\n"), false), None);
        assert_eq!(paste_of(&typed("\n\n"), false), None);
    }

    /// A control chord, an arrow or a mouse event in the burst keeps the burst as events, so the app sees the key.
    #[test]
    fn a_mouse_event_is_not_a_paste() {
        let mut mouse = typed("line one\nline two");
        mouse.push(Event::Mouse(crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Moved,
            column: 1,
            row: 1,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(paste_of(&mouse, false), None);
    }

    /// A control chord or an arrow inside a paste is not run: it is dropped, and the text around it is the paste.
    #[test]
    fn a_control_chord_or_an_arrow_in_a_paste_is_dropped() {
        let mut chord = typed("line one\nline two");
        chord.push(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        )));
        assert_eq!(events(&chord, false), vec![Event::Paste("line one\nline two".into())]);
        let mut arrow = typed("line one\nline two");
        arrow.push(press(KeyCode::Left));
        assert_eq!(events(&arrow, false), vec![Event::Paste("line one\nline two".into())]);
    }

    /// A pasted ESC or Ctrl+C (a raw log, a herdr `send-text`) gives one paste and no Escape or Ctrl+C event: nothing the
    /// paste holds runs as a key.
    #[test]
    fn an_escape_or_ctrl_c_in_a_paste_gives_no_key_event() {
        let mut burst = typed("line one\x1b\nline two");
        burst.insert(
            burst.len() - 2,
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL,
                KeyEventKind::Press,
            )),
        );
        assert_eq!(events(&burst, false), vec![Event::Paste("line one\nline two".into())]);
    }

    /// `AltGr` types `@ { } [ ] \ €` as Control and Alt with the character: a paste of such code is one paste, and its
    /// characters are text, not chords.
    #[test]
    fn an_altgr_paste_with_braces_is_one_paste() {
        assert_eq!(
            events(&typed_with_altgr("code{x}\n[item]"), false),
            vec![Event::Paste("code{x}\n[item]".into())]
        );
    }

    /// `AltGr` characters typed on their own (no line end in the burst) are keys, and each one is typed: none is a chord.
    #[test]
    fn altgr_characters_on_their_own_are_keys() {
        assert_eq!(paste_of(&typed_with_altgr("@{[]}\\€"), false), None);
        assert_eq!(
            events(&typed_with_altgr("@{[]}\\€"), false),
            typed_with_altgr("@{[]}\\€")
        );
    }

    /// The console queues a focus or resize event before the keys of a paste when the window changes (the start of the
    /// engine is one): the paste is still one paste.
    #[test]
    fn a_focus_or_resize_event_does_not_stop_a_paste() {
        let mut events = vec![Event::FocusGained, Event::Resize(120, 40)];
        events.extend(typed("line one\nline two"));
        events.push(Event::FocusLost);
        assert_eq!(paste_of(&events, false).as_deref(), Some("line one\nline two"));
    }

    /// Shift is part of typing a capital letter or a symbol, so it does not stop a paste.
    #[test]
    fn shift_is_part_of_the_text() {
        let mut events = vec![Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('H'),
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
        ))];
        events.extend(typed("ello"));
        events.push(press(KeyCode::Enter));
        events.push(press(KeyCode::Char('b')));
        assert_eq!(paste_of(&events, false).as_deref(), Some("Hello\nb"));
    }

    /// The markers as key presses (the Escape key, then `[200~`): a paste between them is one `Event::Paste`, its CRLF
    /// line ends one newline each, and nothing in it is a key the app would submit on.
    #[test]
    fn a_bracketed_paste_with_crlf_is_one_paste_and_submits_nothing() {
        assert_eq!(
            events(&typed("\x1b[200~line one\r\nline two\r\nline three\x1b[201~"), false),
            vec![Event::Paste("line one\nline two\nline three".into())]
        );
    }

    /// The bracketed-paste characters typed without their Escape key are text: a paste of the literal `[200~` keeps them.
    #[test]
    fn literal_paste_markers_without_an_escape_key_are_text() {
        assert_eq!(
            events(&typed("[200~a\nb[201~"), false),
            vec![Event::Paste("[200~a\nb[201~".into())]
        );
    }

    /// Keys outside the markers are keys as they were typed; the paste between them is one paste.
    #[test]
    fn keys_around_a_paste_stay_keys() {
        let burst = typed("ab\x1b[200~x\ny\x1b[201~cd");
        let expected = [typed("ab"), vec![Event::Paste("x\ny".into())], typed("cd")].concat();
        assert_eq!(events(&burst, false), expected);
    }

    /// The wait grows with the text of the read, up to its limits, and is used up by the time already waited.
    #[test]
    fn a_read_waits_longer_the_more_text_it_holds() {
        let ms = Duration::from_millis;
        assert!(patience(3, Duration::ZERO) < ms(1), "typed keys");
        assert_eq!(patience(40, Duration::ZERO), ms(10));
        assert_eq!(patience(40, ms(4)), ms(6));
        assert_eq!(patience(100_000, ms(800)), ms(95));
        assert_eq!(patience(100_000, ms(950)), ms(50));
        assert_eq!(patience(usize::MAX, ms(1000)), Duration::ZERO);
    }

    /// An open paste ends with its time or its event count, whichever comes first; a shorter one stays open.
    #[test]
    fn an_open_paste_ends_at_its_time_or_event_cap() {
        assert!(!open_paste_is_full(Duration::from_secs(9), 10));
        assert!(open_paste_is_full(PASTE_MAX_OPEN, 10));
        assert!(open_paste_is_full(Duration::from_secs(1), PASTE_MAX_EVENTS));
    }

    /// A paste whose end marker has not come (the read ended in it) is the rest of the read, one paste.
    #[test]
    fn an_unended_paste_is_one_paste() {
        assert_eq!(
            events(&typed("\x1b[200~a\nb"), false),
            vec![Event::Paste("a\nb".into())]
        );
    }

    /// An end marker with no start before it (its paste ended with an earlier read) is dropped with its keys.
    #[test]
    fn a_stray_end_marker_is_dropped() {
        assert_eq!(events(&typed("x\x1b[201~y"), false), [typed("x"), typed("y")].concat());
    }

    /// Timing: the 131,072 key records of a 64 KB paste written without markers, through the rule. It is one paste, in
    /// tens of milliseconds. Run with `cargo test -p spidair-tui --lib --release -- --ignored --nocapture key_records_of_a_64_kb_paste`.
    #[test]
    #[ignore = "timing; run with --release"]
    fn key_records_of_a_64_kb_paste_are_one_paste_in_milliseconds() {
        let payload = format!("{}\nline two", "x".repeat(64 * 1024 - 9));
        let records = typed(&payload);
        assert_eq!(records.len(), 131_072);
        let started = Instant::now();
        let out = events(&records, false);
        println!(
            "burst events of 131072 key records: {} us",
            started.elapsed().as_micros()
        );
        assert_eq!(out, vec![Event::Paste(payload)]);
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
