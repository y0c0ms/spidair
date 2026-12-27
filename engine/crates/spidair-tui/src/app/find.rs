//! The find bar in the app shell: ctrl+f, the view it searches (the one that has the keys), the keys while it is open,
//! the clicks on its buttons, and the row it takes under the tab strip.
//!
//! The bar is [`crate::find::Bar`] and knows nothing about a view; the searching is each view's own
//! ([`Transcript::find`](crate::transcript::Transcript::find) over the blocks' texts,
//! [`EditView::find`](crate::panel::edit::EditView::find) over the buffer). This module is the half that routes between
//! them: it opens the bar over the view that had the keys, hands it every key while it is open (Ctrl+C keeps its double
//! press, and a dialog in front takes its own), and reads the counter from the view each frame, so output that arrives
//! while the bar is open moves it.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};

use super::App;
use crate::find::{Bar, Button};
use crate::panel::tabs::Current;

/// The view the bar searches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// The transcript on show (the Agent's, or a run tab's): every block's text, the output of a collapsed call included.
    Transcript,
    /// The open file's buffer in the edit pane.
    Edit,
}

impl Target {
    /// The view on show in the main area: the edit pane's file when its tab is current (opening a file gives the pane
    /// the keys), the transcript otherwise. Never the prompt, whose own ctrl+f (the emacs cursor move) this key took.
    fn on_show(app: &App) -> Self {
        if matches!(app.tabs.current(), Current::File(_)) {
            Self::Edit
        } else {
            Self::Transcript
        }
    }
}

/// The open find bar: its query and counter and the view it searches.
pub(super) struct Find {
    pub(super) bar: Bar,
    pub(super) target: Target,
    /// A search that has to read the stored history first, and whether a frame has said so yet.
    reading: Option<Reading>,
}

/// Where a search is that waits for the stored history (see [`App::read_for_find`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// Asked: no frame shows that it is reading yet.
    Asked,
    /// The bar says it is reading: the next tick reads and searches.
    Shown,
}

impl App {
    /// Ctrl+F and Ctrl+Shift+F: opens the find bar over the view on show (the edit pane's file when its tab is current,
    /// else the transcript). An open bar on that view stays as it is, so the key only puts the caret back in the query;
    /// one on the other view is closed first, so the highlights always belong to the view being searched.
    pub(super) fn open_find(&mut self) {
        let target = Target::on_show(self);
        if self.find.as_ref().is_some_and(|find| find.target == target) {
            return;
        }
        self.close_find();
        self.find = Some(Find {
            bar: Bar::new(),
            target,
            reading: None,
        });
        self.dirty = true;
    }

    /// Esc or `Done`: closes the bar, clears the highlights, and leaves the view scrolled where it is.
    pub(super) fn close_find(&mut self) {
        let Some(find) = self.find.take() else {
            return;
        };
        match find.target {
            Target::Transcript => self.shown_transcript_mut().find_clear(),
            Target::Edit => self.edit.find_clear(),
        }
        self.dirty = true;
    }

    /// Whether the bar has the keys: it is open, with no overlay panel and no dialog in front of it.
    pub(super) fn find_takes_keys(&self) -> bool {
        self.find.is_some() && !self.overlay_open() && self.dialogs.is_empty()
    }

    /// A key while the bar has the keys: characters edit the query (Backspace, Delete, Left, Right, Home and End move
    /// in it), Down and Enter step to the next match, Up and Shift+Enter to the previous one (both wrap), and Esc
    /// closes the bar. Every other key is swallowed: the prompt, the panels and the panes wait while it is open.
    pub(super) fn find_key(&mut self, key: KeyEvent, now: Instant) -> bool {
        if self.find.is_none() {
            return false;
        }
        match key.code {
            KeyCode::Esc => self.close_find(),
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => self.find_step(false),
            KeyCode::Enter | KeyCode::Down => self.find_step(true),
            KeyCode::Up => self.find_step(false),
            KeyCode::Char(c) if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) => {
                self.find_edit(|bar| bar.type_char(c), now);
            }
            KeyCode::Backspace => self.find_edit(Bar::backspace, now),
            KeyCode::Delete => self.find_edit(Bar::delete, now),
            KeyCode::Left => self.find_edit(Bar::left, now),
            KeyCode::Right => self.find_edit(Bar::right, now),
            KeyCode::Home => self.find_edit(Bar::home, now),
            KeyCode::End => self.find_edit(Bar::end, now),
            _ => {}
        }
        self.dirty = true;
        true
    }

    /// Pasted text while the bar has the keys: into the query at its caret, on one line.
    pub(super) fn find_paste(&mut self, text: &str, now: Instant) {
        let line = crate::text::one_line(text);
        let insert = |bar: &mut Bar| {
            for c in line.chars() {
                bar.type_char(c);
            }
            !line.is_empty()
        };
        self.find_edit(insert, now);
        self.dirty = true;
    }

    /// Runs a key's `edit` on the query, and hands the searched view the query again when the text changed (a caret
    /// move does not search again).
    pub(super) fn find_edit(&mut self, edit: impl FnOnce(&mut Bar) -> bool, now: Instant) {
        if !self.find.as_mut().is_some_and(|find| edit(&mut find.bar)) {
            return;
        }
        let Some(find) = self.find.as_ref() else {
            return;
        };
        let (target, query) = (find.target, find.bar.text().to_owned());
        match target {
            // Reading a long session takes a moment on this thread: a frame says so first.
            Target::Transcript if !query.is_empty() && self.shown_transcript_mut().has_stored_history() => {
                if let Some(find) = self.find.as_mut() {
                    find.reading.get_or_insert(Reading::Asked);
                    find.bar.set_reading(true);
                }
            }
            Target::Transcript => {
                if let Some(find) = self.find.as_mut() {
                    find.reading = None;
                    find.bar.set_reading(false);
                }
                self.shown_transcript_mut().find(&query, now);
            }
            Target::Edit => self.edit.find(&query),
        }
    }

    /// A frame was drawn: a search that waits to read the stored history has said so (or the screen is too small to say
    /// anything) and may read now.
    pub(super) fn find_drawn(&mut self) {
        if let Some(reading) = self.find.as_mut().and_then(|find| find.reading.as_mut()) {
            *reading = Reading::Shown;
        }
    }

    /// Whether a search has said it is reading the stored history and can do so now.
    pub(super) fn find_read_due(&self) -> bool {
        self.find
            .as_ref()
            .is_some_and(|find| find.reading == Some(Reading::Shown))
    }

    /// Reads the stored history and searches it, once a frame has said so. True when it did.
    pub(super) fn read_for_find(&mut self, now: Instant) -> bool {
        if !self.find_read_due() {
            return false;
        }
        let Some(find) = self.find.as_mut() else {
            return false;
        };
        find.reading = None;
        find.bar.set_reading(false);
        let query = find.bar.text().to_owned();
        self.shown_transcript_mut().find(&query, now);
        true
    }

    /// The next (`forward`) or previous match of the searched view, wrapping.
    fn find_step(&mut self, forward: bool) {
        match self.find.as_ref().map(|find| find.target) {
            Some(Target::Transcript) => self.shown_transcript_mut().find_step(forward),
            Some(Target::Edit) => self.edit.find_step(forward),
            None => {}
        }
        self.dirty = true;
    }

    /// The counter the bar shows: the current match (1-based, 0 when there is none) and how many the searched view has.
    fn find_counts(&mut self) -> (usize, usize) {
        match self.find.as_ref().map(|find| find.target) {
            Some(Target::Transcript) => self.shown_transcript_mut().find_counts(),
            Some(Target::Edit) => self.edit.find_counts(),
            None => (0, 0),
        }
    }

    /// Paints the bar into `area` (one row of the main area) and returns where the query's caret goes.
    pub(super) fn draw_find(&mut self, area: Rect, buf: &mut Buffer) -> Option<Position> {
        let counts = self.find_counts();
        let mode = self.side.icon_mode();
        let theme = &self.theme;
        let find = self.find.as_mut()?;
        find.bar.render(area, buf, theme, mode, counts);
        find.bar.cursor()
    }

    /// A press on the bar: its `^`, `v` and `Done` do their part, and a press anywhere else on the row is swallowed
    /// (a selection must not start over a bar that has the keys). True when the event was the bar's.
    pub(super) fn find_mouse(&mut self, m: MouseEvent) -> bool {
        if self.find.is_none() || !matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) {
            return false;
        }
        let pos = Position::new(m.column, m.row);
        if !self.find_area.contains(pos) {
            return false;
        }
        match self.find.as_ref().and_then(|find| find.bar.button_at(pos)) {
            Some(Button::Previous) => self.find_step(false),
            Some(Button::Next) => self.find_step(true),
            Some(Button::Done) => self.close_find(),
            None => {}
        }
        self.dirty = true;
        true
    }
}
