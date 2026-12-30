//! The Files view's search bar (`/`): the `name` chip that filters the rows as it is typed (local, instant, through
//! [`FilesView::refilter`]) and the `contents` chip that searches inside the files of the shown folder (the streamed
//! worker of [`search`], its rows and its own selection). It owns the bar's keys (typing, the motions, `Tab`, `Enter`,
//! `Esc`), the query-to-mode rules (a second word flips to `contents`), the start and stop of a search, and the pump that
//! takes what the worker streamed ([`FilesView::pump_search`], called by the parent's [`FilesView::pump`]). The bar's
//! focus and query live on the view; the list-side helpers it calls (`refilter`, `open`, `move_by`, `page_by`,
//! `open_hit`) stay in the parent.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{FilesView, Focus, Mode};
use crate::panel::files::render::Edit;
use crate::panel::files::search;

impl FilesView {
    /// `/`: the search bar opens, matching names.
    pub(super) fn start_search(&mut self) {
        self.focus = Focus::Search;
        self.mode = Mode::Name;
        self.query = Edit::default();
        self.error = None;
        self.pressed = None;
        self.refilter();
    }

    /// The word the contents search looks for: the first one of the query. (`pub(super)`: the parent's tests read it.)
    pub(super) fn term(&self) -> String {
        self.query.text.split_whitespace().next().unwrap_or("").to_owned()
    }

    /// Keeps only the first word, the term the `name` chip searches.
    fn keep_first(&mut self) {
        let term = self.term();
        self.query = Edit::new(term);
    }

    /// `Esc` in the search bar: it stops a search mid-stream, then goes back to names keeping the first word, and
    /// closes the bar once it is back to names.
    fn search_esc(&mut self) -> bool {
        if self.in_contents() {
            if self.live.as_ref().is_some_and(search::Running::running) {
                self.stop_search();
                return true;
            }
            self.mode = Mode::Name;
            self.keep_first();
            self.refilter();
            return true;
        }
        self.focus = Focus::None;
        self.close_search();
        self.refilter();
        self.selected = 0;
        true
    }

    /// Moves the chip between `name` and `contents`, starting or stopping the search with it.
    fn flip(&mut self) {
        match self.mode {
            Mode::Name => {
                self.mode = Mode::Contents;
                self.start_contents();
            }
            Mode::Contents => {
                self.mode = Mode::Name;
                self.stop_search();
                self.keep_first();
                self.refilter();
            }
        }
    }

    /// The query changed: names filter in place, contents restart on the new first word.
    fn query_changed(&mut self) {
        if self.mode == Mode::Name && self.query.text.split_whitespace().nth(1).is_some() {
            self.mode = Mode::Contents;
            self.start_contents();
            return;
        }
        if self.mode == Mode::Contents {
            self.start_contents();
        } else {
            self.refilter();
        }
    }

    /// Starts the contents search of the query's first word inside the shown folder, cancelling the one before (its
    /// `rg` child is killed, its walk flagged) and dropping the hits it had.
    fn start_contents(&mut self) {
        self.stop_search();
        self.hits.clear();
        self.hit_at = 0;
        self.hit_scroll = 0;
        self.error = None;
        let term = self.term();
        if term.is_empty() || self.dir.as_os_str().is_empty() || !self.dir.is_dir() {
            return;
        }
        self.live = Some(search::Running::start(&self.dir, &term));
    }

    /// Stops the search under way and forgets it; the hits found so far stay.
    fn stop_search(&mut self) {
        self.live = None;
    }

    /// Clears everything the search bar holds, for a move to another folder.
    pub(super) fn close_search(&mut self) {
        self.stop_search();
        self.mode = Mode::Name;
        self.query = Edit::default();
        self.hits.clear();
        self.hit_at = 0;
        self.hit_scroll = 0;
    }

    /// A key in the search bar: typing, the motions of the results, `Tab`, `Enter` and `Esc`.
    pub(super) fn search_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => return self.search_esc(),
            KeyCode::Tab => self.flip(),
            KeyCode::Enter if self.in_contents() => return self.open_hit(),
            KeyCode::Enter => {
                let opened = self.open();
                if opened {
                    self.focus = Focus::None;
                    self.close_search();
                    self.refilter();
                }
                return opened;
            }
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::PageUp => self.page_by(-1),
            KeyCode::PageDown => self.page_by(1),
            KeyCode::Backspace if self.query.backspace() => self.query_changed(),
            KeyCode::Delete if self.query.delete() => self.query_changed(),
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
