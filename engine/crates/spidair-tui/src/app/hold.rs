//! The app's side of hold to speak ([`crate::voice::hold`]): which key and mouse events hold it, the words into the prompt
//! at the cursor, and what is asked of the terminal for it (the release of a key, and the focus while it records).

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::widgets::{Clear, Widget};

use super::{App, AppCommand, term};
use crate::keys::Action;
use crate::text::slice_or_empty;
use crate::voice::VoiceCommand;
use crate::voice::controls::Hit;
use crate::voice::hold::{Ask, Report, for_prompt};
use crate::voice::hold_render;

impl App {
    /// Whether a speech server is set. With one the button shows, and the terminal is asked to report a key's release.
    pub(super) fn set_hold_ready(&mut self, ready: bool) {
        self.voice.hold_ready = ready;
        if ready {
            self.queue_terminal_bytes(term::want_releases());
            self.dirty = true;
        }
    }

    /// Carries out what the state asks.
    fn hold_asks(&mut self, ask: Option<Ask>) -> Option<AppCommand> {
        let ask = ask?;
        self.dirty = true;
        self.voice.strip.set_talking(matches!(ask, Ask::Start(_)));
        self.queue_terminal_bytes(term::report_focus(matches!(ask, Ask::Start(_))));
        Some(AppCommand::Voice(VoiceCommand::Hold(ask)))
    }

    /// What of `ev` belongs to a recording before anything else sees it: the key that holds it (its repeats and its
    /// release), Esc, and the focus. `None`: the event is not its.
    #[expect(clippy::option_option, reason = "whether the event was used, and what it asks for")]
    pub(super) fn hold_event(&mut self, ev: &Event, now: Instant) -> Option<Option<AppCommand>> {
        match ev {
            Event::Key(key) if key.kind == KeyEventKind::Release => {
                self.voice.hold.release_seen();
                if !self.voice.hold.is_held_key(key.code) {
                    return None;
                }
                let ask = self.voice.hold.key(key.code, key.kind, now);
                Some(self.hold_asks(ask))
            }
            Event::Key(key) if self.voice.hold.is_held_key(key.code) => {
                let ask = self.voice.hold.key(key.code, key.kind, now);
                self.dirty = true;
                Some(self.hold_asks(ask))
            }
            Event::Key(KeyEvent {
                code: KeyCode::Esc,
                modifiers: KeyModifiers::NONE,
                ..
            }) => {
                let ask = self.voice.hold.cancel()?;
                Some(self.hold_asks(Some(ask)))
            }
            Event::Key(_) => {
                self.voice.hold.other_key();
                None
            }
            Event::FocusLost => {
                let ask = self.voice.hold.left(now);
                Some(self.hold_asks(ask))
            }
            _ => None,
        }
    }

    /// The hold key was pressed while the prompt has the keys.
    pub(super) fn hold_key(&mut self, key: KeyEvent, now: Instant) -> Option<AppCommand> {
        let ask = self.voice.hold.key(key.code, key.kind, now);
        self.hold_asks(ask)
    }

    /// The mouse on the button: down starts, up ends, and so does sliding away with the button down.
    #[expect(clippy::option_option, reason = "whether the event was used, and what it asks for")]
    pub(super) fn hold_mouse(&mut self, m: MouseEvent, now: Instant) -> Option<Option<AppCommand>> {
        let at = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::Drag(MouseButton::Left) if self.voice.hold.by_button() => {
                let ask = self.voice.hold.slide(at, now);
                Some(self.hold_asks(ask))
            }
            // A press while the button is held: the release before it was lost.
            MouseEventKind::Up(MouseButton::Left) | MouseEventKind::Down(_) if self.voice.hold.by_button() => {
                let ask = self.voice.hold.release_button(now);
                Some(self.hold_asks(ask))
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let button = self.hold_button_at(at)?;
                let ask = self.voice.hold.press_button(button, now);
                Some(self.hold_asks(ask))
            }
            _ => None,
        }
    }

    fn hold_button_at(&self, at: Position) -> Option<Rect> {
        if self.overlay_open() || !self.prompt_line_shown() {
            return None;
        }
        self.voice
            .controls
            .hits()
            .iter()
            .find(|(r, hit)| *hit == Hit::Hold && r.contains(at))
            .map(|(r, _)| *r)
    }

    /// The clock of a held key, which may end the recording.
    pub(super) fn tick_hold(&mut self, now: Instant) {
        let ask = self.voice.hold.tick(now);
        if let Some(command) = self.hold_asks(ask) {
            self.send_command(command);
        }
    }

    /// The host reports on the recording; its words go into the prompt at the cursor.
    pub(super) fn hold_report(&mut self, report: Report) {
        let was_open = self.voice.hold.is_open();
        let words = self.voice.hold.report(report);
        if was_open && !self.voice.hold.is_open() {
            self.queue_terminal_bytes(term::report_focus(false));
            self.voice.strip.set_talking(false);
        }
        if let Some(words) = words {
            let text = self.editor.text();
            let at = self.editor.cursor_offset();
            let words = for_prompt(slice_or_empty(&text, ..at), &words, slice_or_empty(&text, at..));
            self.editor.insert_text(&words);
        }
        self.dirty = true;
    }

    /// Whether the button of hold to speak is drawn on a screen `width` columns wide.
    pub(super) fn hold_button_shown(&self, width: u16) -> bool {
        self.voice.hold_ready && self.prompt_line_shown() && width >= hold_render::MIN_WIDTH
    }

    /// Paints the button on the prompt's frame (`input`) and the sign over it, on the first rows of `panel`, on a screen
    /// `width` columns wide.
    pub(super) fn paint_hold(&mut self, (panel, input): (Rect, Rect), width: u16, buf: &mut Buffer) {
        let key = self.keymap.label(Action::HoldToSpeak);
        let tier = self.glyph_tier;
        if self.voice.hold.shows() {
            let area = Rect {
                height: panel.height.min(hold_render::ROWS),
                ..panel
            };
            Clear.render(area, buf);
            let named = key.as_deref().unwrap_or("the key");
            hold_render::paint(area, buf, &self.theme, &self.voice.hold, (tier, named));
        }
        if !self.hold_button_shown(width) {
            return;
        }
        // The key is the prompt's: while something else has the keys, the button is all there is.
        let key = key.filter(|_| !self.keys_elsewhere());
        let area = hold_render::paint_button(input, buf, &self.theme, &self.voice.hold, (tier, key.as_deref()));
        if let Some(area) = area {
            self.voice.controls.add_hit(area, Hit::Hold);
        }
    }
}

#[cfg(test)]
#[path = "hold_tests.rs"]
mod tests;
