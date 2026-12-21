//! The Files tab's search field: what it types, what the two buttons do, and what `enter`, the arrows and `esc` do with
//! the results. While the field has the focus it has every key: typed text is the query and nothing reaches the prompt.
//! `tab` flips `Names` (the project's paths, fuzzily, from the index) and `Contents` (the lines inside its files, the
//! streaming search), and `esc` gives the keys back to the list — the query and its results stay.
//!
//! The field's state is the view's ([`FilesView::query`], [`FilesView::mode`], [`FilesView::live`]); this module owns the
//! keys, the mode rules, the start and stop of a contents search, and the pump that takes what the worker streamed.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::keys::root_chord;
use super::{FilesView, Focus, Mode};
use crate::panel::files::search;

impl FilesView {
    /// A key in the search field: typing, the motions of the results, `tab`, `enter` and `esc`. False for a key the
    /// field does not use (the panel's).
    pub(super) fn search_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => self.focus = Focus::None,
            KeyCode::Tab => self.flip_mode(),
            KeyCode::Enter => {
                let opened = if root_chord(key) {
                    self.open_as(true)
                } else {
                    self.open()
                };
                if opened {
                    self.focus = Focus::None;
                }
                return true;
            }
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::PageUp => self.page_by(-1),
            KeyCode::PageDown => self.page_by(1),
            KeyCode::Backspace => {
                if self.query.backspace() {
                    self.query_changed();
                }
            }
            KeyCode::Delete => {
                if self.query.delete() {
                    self.query_changed();
                }
            }
            KeyCode::Left => {
                self.query.left();
            }
            KeyCode::Right => {
                self.query.right();
            }
            KeyCode::Home => self.query.at = 0,
            KeyCode::End => self.query.at = self.query.text.len(),
            KeyCode::Char(c) if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => {
                self.query.insert(c);
                self.query_changed();
            }
            _ => return false,
        }
        true
    }

    /// `tab`: the field flips between the names and the contents.
    fn flip_mode(&mut self) {
        let next = match self.mode {
            Mode::Name => Mode::Contents,
            Mode::Contents => Mode::Name,
        };
        self.set_mode(next);
    }

    /// Makes `mode` the mode in use (the buttons and `tab`): the results start over in it.
    pub(super) fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        self.selected = 0;
        self.follow = true;
        match mode {
            Mode::Name => {
                self.stop_search();
                self.refind();
            }
            Mode::Contents => self.start_contents(),
        }
    }

    /// The query changed: the names are matched again, and a contents search restarts on the new query.
    fn query_changed(&mut self) {
        self.selected = 0;
        self.hit_at = 0;
        self.hit_scroll = 0;
        self.follow = true;
        match self.mode {
            Mode::Name => self.refind(),
            Mode::Contents => self.start_contents(),
        }
    }

    /// Starts the contents search of the query over the project, cancelling the one before (its `rg` child is killed,
    /// its walk flagged) and dropping the hits it had. An empty query starts nothing.
    pub(super) fn start_contents(&mut self) {
        self.stop_search();
        self.hits.clear();
        self.hit_at = 0;
        self.hit_scroll = 0;
        self.error = None;
        let term = self.query.text.trim().to_owned();
        let scope = self.scope().to_path_buf();
        if term.is_empty() || scope.as_os_str().is_empty() || !scope.is_dir() {
            return;
        }
        self.live = Some(search::Running::start(&scope, &term));
    }

    /// Stops the search under way and forgets it; the hits found so far stay.
    fn stop_search(&mut self) {
        self.live = None;
    }

    /// Takes what the contents search streamed since the last frame: its new matches, and why it stopped.
    pub(super) fn pump_search(&mut self) {
        let Some(live) = self.live.as_mut() else { return };
        let streamed = live.drain();
        for hit in streamed.hits {
            if self.hits.len() < search::MAX_HITS {
                self.hits.push(hit);
            }
        }
        if let Some(err) = streamed.error {
            self.error = Some(err);
        }
    }
}
