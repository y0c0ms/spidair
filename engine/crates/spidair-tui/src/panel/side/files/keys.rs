//! The Files list's keys: the menu's while one is open, the moves and the opens, the places (the history, home, the
//! session folder, the roots by number, the path field and the search field) and the keys that act on the view (pins,
//! changed only, sort, reload, attach and edit).

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::FilesView;
use crate::panel::files::render::home_dir;
use crate::panel::side::ViewRequest;

/// A key with no modifier but `shift`: the letter is typed as it is, and a `ctrl` or `alt` chord is not a plain key.
fn plain(key: KeyEvent) -> bool {
    key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

/// `shift+enter`, or `alt+enter` (what a terminal without the keyboard protocol sends for it): `enter` that makes a
/// folder the view root (see [`FilesView::open_as`]).
pub(super) fn root_chord(key: KeyEvent) -> bool {
    key.code == KeyCode::Enter && (key.modifiers == KeyModifiers::SHIFT || key.modifiers == KeyModifiers::ALT)
}

impl FilesView {
    /// A key while a menu is open: the moves, `enter` opens the row, `esc` closes the menu, a digit chooses a root.
    /// False for any other key, which the list then takes.
    pub(super) fn menu_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc => self.close_menu(),
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::Enter => return self.open(),
            KeyCode::Char(c @ '1'..='9') if plain(key) => return self.choose_digit(c),
            _ => return false,
        }
        true
    }

    /// A key in the list: the moves and the opens, then the places, then the keys that act on the view.
    pub(super) fn list_key(&mut self, key: KeyEvent) -> bool {
        if root_chord(key) {
            return self.open_as(true);
        }
        self.move_key(key) || self.place_key(key) || self.file_key(key)
    }

    /// The moves and the opens of the list.
    fn move_key(&mut self, key: KeyEvent) -> bool {
        let plain = plain(key);
        match key.code {
            KeyCode::Up => self.move_by(-1),
            KeyCode::Down => self.move_by(1),
            KeyCode::PageUp => self.page_by(-1),
            KeyCode::PageDown => self.page_by(1),
            KeyCode::Char('k') if plain => self.move_by(-1),
            KeyCode::Char('j') if plain => self.move_by(1),
            KeyCode::Char('g') if plain => self.select_row(0),
            KeyCode::Char('G') if plain => self.select_row(self.seen().saturating_sub(1)),
            // A key the list documents is the list's, with nothing to do too: else it goes on into the prompt.
            KeyCode::Enter => {
                self.open();
            }
            KeyCode::Right | KeyCode::Char('l') if plain => {
                self.open();
            }
            KeyCode::Left | KeyCode::Backspace | KeyCode::Char('h') if plain => {
                self.up_or_collapse();
            }
            KeyCode::Char(' ') if plain => {
                self.fold();
            }
            _ => return false,
        }
        true
    }

    /// The places: the history, home, the session folder, the filesystem root, the search field, the path field, and
    /// the roots by number.
    fn place_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers == KeyModifiers::CONTROL && key.code == KeyCode::Char('l') {
            return self.start_path();
        }
        if !plain(key) {
            return false;
        }
        match key.code {
            KeyCode::Char('/') => self.focus_search(),
            KeyCode::Char('[') => {
                self.back();
            }
            KeyCode::Char(']') => {
                self.forward();
            }
            KeyCode::Char('\\') => {
                self.go_filesystem_root();
            }
            KeyCode::Char(c @ ('~' | '.')) => {
                if c == '.' {
                    self.go_session();
                } else if let Some(home) = home_dir() {
                    self.go(home);
                }
            }
            KeyCode::Char(c @ '1'..='9') => {
                self.choose_digit(c);
            }
            _ => return false,
        }
        true
    }

    /// `\`: the filesystem root of the folder shown.
    fn go_filesystem_root(&mut self) -> bool {
        let root = self
            .dir
            .ancestors()
            .last()
            .filter(|root| !root.as_os_str().is_empty())
            .map(Path::to_path_buf);
        root.is_some_and(|root| self.go(root))
    }

    /// A digit `1`–`9`: the button of that number on the roots row (the first is the session folder).
    fn choose_digit(&mut self, digit: char) -> bool {
        let item = digit
            .to_digit(10)
            .and_then(|d| d.checked_sub(1))
            .and_then(|n| usize::try_from(n).ok());
        match item {
            Some(item) => self.choose(item),
            None => false,
        }
    }

    /// The keys that act on the view: the changed-only filter, the sort, the reload, the pins, attach and edit.
    fn file_key(&mut self, key: KeyEvent) -> bool {
        if key.modifiers == KeyModifiers::ALT {
            return match key.code {
                KeyCode::Left => self.move_pin(-1),
                KeyCode::Right => self.move_pin(1),
                _ => false,
            };
        }
        if !plain(key) {
            return false;
        }
        match key.code {
            KeyCode::Char('c') => {
                self.toggle_changed();
            }
            KeyCode::Char('s') => self.cycle_sort(),
            KeyCode::Char('r') => {
                self.reload_all();
            }
            KeyCode::Char('+') => {
                self.pin_current();
            }
            KeyCode::Char('x') => {
                self.unpin_here();
            }
            KeyCode::Char('@') => {
                self.attach();
            }
            KeyCode::Char('e') => {
                self.edit_selected();
            }
            _ => return false,
        }
        true
    }

    /// `x`: unpins the folder the button unpins (see [`FilesView::unpins`]), else the pinned root the view is in (nothing
    /// when that is not a pin).
    fn unpin_here(&mut self) -> bool {
        match self.unpins().or_else(|| self.lit.clone()) {
            Some(lit) => self.unpin(&lit),
            None => false,
        }
    }

    /// `e`: the selected file opens in the edit view, as `enter` opens it (a folder is not a file: nothing).
    fn edit_selected(&mut self) -> bool {
        match self.selected_file() {
            Some(path) => {
                self.request = Some(ViewRequest::OpenEditView { path, line: None });
                true
            }
            None => false,
        }
    }
}
