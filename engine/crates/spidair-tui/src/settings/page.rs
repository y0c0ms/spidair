//! The settings page: the items (group headings, rows, the save-all action), the cursor, the inline number edit and
//! the key map. Port of `handlePageKey`, `moveCursor` and `buildItems`, with the number dialog inline.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use serde_json::Value;

use super::row::{Dir, RowKind, SaveKey, SettingRow, next_value, number_value, parse_number};

/// The label of the one action.
pub(super) const SAVE_ALL_LABEL: &str = "Save these as defaults";

/// One line of the page's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Item {
    /// A group heading (or the Actions heading). Never selected.
    Heading(String),
    /// A row, by its index in the page's rows.
    Row(usize),
    /// Saves every row that has a save key.
    SaveAll,
}

/// What the host must do after a key. The page has already applied a [`PageAction::Change`] to its own copy.
#[derive(Debug, Clone, PartialEq)]
pub enum PageAction {
    /// Nothing for the host.
    None,
    /// A row took a new value. Apply it to the session.
    Change {
        /// The row's id.
        id: String,
        /// The new value.
        value: Value,
    },
    /// Write one row's value where its save key names.
    Save {
        /// The row's id.
        id: String,
        /// Where the value goes (settings.json, or web-search.json for a search provider).
        save: SaveKey,
        /// The row's current value.
        value: Value,
    },
    /// Write every row that has a save key, with its current value.
    SaveAll {
        /// The save key and the current value of each such row, in page order.
        entries: Vec<(SaveKey, Value)>,
    },
    /// A button of a buttons row was pressed: the host runs `command`.
    Press {
        /// The row's id.
        id: String,
        /// The slash command of the focused button, without the slash.
        command: String,
    },
    /// Close the page.
    Close,
}

/// An inline number edit on the highlighted row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Edit {
    /// The index of the row being edited.
    pub(super) row: usize,
    /// The typed text.
    pub(super) text: String,
    /// The error line shown under the row after a rejected Enter.
    pub(super) error: Option<String>,
}

/// The settings page over a set of rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsPage {
    pub(super) rows: Vec<SettingRow>,
    pub(super) items: Vec<Item>,
    pub(super) cursor: usize,
    pub(super) edit: Option<Edit>,
    /// The focused button of the cursor's buttons row (see [`RowKind::Buttons`]); 0 on any other row.
    pub(super) button: usize,
}

impl SettingsPage {
    /// The page over `rows`: a heading per group (in order of first appearance) with its rows, then the Actions
    /// heading and the save-all action. The cursor starts on the first selectable item.
    pub fn new(rows: Vec<SettingRow>) -> Self {
        let mut groups: Vec<&str> = Vec::new();
        for row in &rows {
            if !groups.contains(&row.group.as_str()) {
                groups.push(&row.group);
            }
        }
        let mut items = Vec::new();
        for group in groups {
            items.push(Item::Heading(group.to_owned()));
            items.extend(
                rows.iter()
                    .enumerate()
                    .filter(|(_, row)| row.group == group)
                    .map(|(index, _)| Item::Row(index)),
            );
        }
        items.push(Item::Heading("Actions".to_owned()));
        items.push(Item::SaveAll);
        let cursor = items
            .iter()
            .position(|item| !matches!(item, Item::Heading(_)))
            .unwrap_or(0);
        Self {
            rows,
            items,
            cursor,
            edit: None,
            button: 0,
        }
    }

    /// The page over `rows` as a plain list: no group headings and no save-all action. A key that changes a row comes
    /// back as [`PageAction::Change`] for the host to save. The cursor starts on the first row.
    pub fn list(rows: Vec<SettingRow>) -> Self {
        let items = (0..rows.len()).map(Item::Row).collect();
        Self {
            rows,
            items,
            cursor: 0,
            edit: None,
            button: 0,
        }
    }

    /// Shows only the rows `keep` accepts, in their order. The others are not stops of the cursor and keep their values.
    /// The cursor stays on its row when that row is kept, else goes to the first kept row. Only for a list page.
    pub fn show_only(&mut self, keep: impl Fn(&SettingRow) -> bool) {
        let current = self.cursor_index();
        self.items = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| keep(row))
            .map(|(index, _)| Item::Row(index))
            .collect();
        self.cursor = current
            .and_then(|at| self.items.iter().position(|item| *item == Item::Row(at)))
            .unwrap_or(0);
        self.button = 0;
    }

    /// Sets the value of the row `id` without a change (the page is not told of a change): a preview the host is undoing.
    pub fn set_value(&mut self, id: &str, value: Value) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.id == id) {
            row.value = value;
        }
    }

    /// Replaces the row with `row`'s id by `row`; the cursor stays where it is. Nothing happens without such a row.
    pub fn set_row(&mut self, row: SettingRow) {
        if let Some(old) = self.rows.iter_mut().find(|old| old.id == row.id) {
            *old = row;
        }
    }

    /// The focused button of the cursor's buttons row (0 on any other row).
    pub fn button(&self) -> usize {
        self.button
    }

    /// Focuses button `at` of the cursor's buttons row, when there is one. False when the cursor is on another kind
    /// of row or the row has no such button.
    pub fn focus_button(&mut self, at: usize) -> bool {
        let count = match self.cursor_row() {
            Some(SettingRow {
                kind: RowKind::Buttons(buttons),
                ..
            }) => buttons.len(),
            _ => 0,
        };
        if at < count {
            self.button = at;
            true
        } else {
            false
        }
    }

    /// The indices (into [`SettingsPage::rows`]) of the rows shown, in order: every row unless a filter hides some.
    pub fn shown_rows(&self) -> Vec<usize> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Row(index) => Some(*index),
                _ => None,
            })
            .collect()
    }

    /// Replaces the rows of a list page with `rows`. The cursor stays on its row (by id; on the same place when that row is
    /// gone) and an open edit stays with its row: the host sends the rows after every save, also while the page is in use.
    pub fn replace_rows(&mut self, rows: Vec<SettingRow>) {
        let moved = |at: usize| rows.iter().position(|row| row.id == self.rows[at].id);
        let at = self.cursor_index();
        let cursor = at
            .and_then(moved)
            .unwrap_or_else(|| at.unwrap_or(0).min(rows.len().saturating_sub(1)));
        let edit = self.edit.as_ref().and_then(|edit| {
            moved(edit.row).map(|row| Edit {
                row,
                text: edit.text.clone(),
                error: edit.error.clone(),
            })
        });
        *self = Self::list(rows);
        self.cursor = cursor;
        self.edit = edit;
    }

    /// The index (in [`SettingsPage::rows`]) of the row under the cursor, `None` when the cursor is not on a row.
    pub fn cursor_index(&self) -> Option<usize> {
        match self.items.get(self.cursor) {
            Some(Item::Row(index)) => Some(*index),
            _ => None,
        }
    }

    /// The open number edit, if any: the row's index, the typed text, and the error line of a rejected Enter.
    pub fn edit(&self) -> Option<(usize, &str, Option<&str>)> {
        self.edit
            .as_ref()
            .map(|edit| (edit.row, edit.text.as_str(), edit.error.as_deref()))
    }

    /// The rows, with the values the page holds (after its changes).
    pub fn rows(&self) -> &[SettingRow] {
        &self.rows
    }

    /// The row under the cursor, `None` on the save-all action.
    pub fn cursor_row(&self) -> Option<&SettingRow> {
        match self.items.get(self.cursor) {
            Some(Item::Row(index)) => self.rows.get(*index),
            _ => None,
        }
    }

    /// Whether a number edit is open.
    pub fn is_editing(&self) -> bool {
        self.edit.is_some()
    }

    /// Handles one key press and says what the host must do. Key releases are ignored.
    pub fn handle_key(&mut self, key: KeyEvent) -> PageAction {
        if key.kind == KeyEventKind::Release {
            return PageAction::None;
        }
        if self.edit.is_some() {
            return self.edit_key(key);
        }
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => PageAction::Close,
            KeyCode::Up => {
                self.move_cursor(-1);
                PageAction::None
            }
            KeyCode::Down => {
                self.move_cursor(1);
                PageAction::None
            }
            KeyCode::Enter => self.enter(),
            KeyCode::Char(' ') if plain => self.enter(),
            KeyCode::Left => self.arrow(Dir::Back),
            KeyCode::Right => self.arrow(Dir::Forward),
            KeyCode::Char('s' | 'S') if plain => self.save(),
            _ => PageAction::None,
        }
    }

    /// Puts the cursor on the row at `index` (the page's own order) when that row is shown.
    pub fn select_row(&mut self, index: usize) {
        if let Some(at) = self
            .items
            .iter()
            .position(|item| matches!(item, Item::Row(row) if *row == index))
        {
            self.cursor = at;
            self.button = 0;
        }
    }

    /// Moves the cursor one selectable item (skipping headings) in `dir`. Never wraps.
    fn move_cursor(&mut self, dir: isize) {
        let mut at = self.cursor;
        loop {
            let Some(next) = at.checked_add_signed(dir) else { return };
            if next >= self.items.len() {
                return;
            }
            at = next;
            if !matches!(self.items[at], Item::Heading(_)) {
                self.cursor = at;
                self.button = 0;
                return;
            }
        }
    }

    /// Left or right: on a buttons row the focus moves to the neighbour button (it does not wrap), on any other row the
    /// value changes.
    fn arrow(&mut self, dir: Dir) -> PageAction {
        let Some(SettingRow {
            kind: RowKind::Buttons(buttons),
            ..
        }) = self.cursor_row()
        else {
            return self.change(dir);
        };
        self.button = match dir {
            Dir::Back => self.button.saturating_sub(1),
            Dir::Enter | Dir::Forward => (self.button + 1).min(buttons.len().saturating_sub(1)),
        };
        PageAction::None
    }

    /// Enter on a buttons row: the focused button's command.
    fn press(&self) -> PageAction {
        match self.cursor_row() {
            Some(SettingRow {
                id,
                kind: RowKind::Buttons(buttons),
                ..
            }) => buttons
                .get(self.button)
                .map_or(PageAction::None, |button| PageAction::Press {
                    id: id.clone(),
                    command: button.command.clone(),
                }),
            _ => PageAction::None,
        }
    }

    /// Enter: starts a number edit, toggles or cycles forward, or saves all on the action.
    fn enter(&mut self) -> PageAction {
        // The cursor can be past the items: a filter that matches nothing leaves an empty list (an earlier index panicked).
        let index = match self.items.get(self.cursor) {
            Some(Item::SaveAll) => return self.save_all(),
            Some(Item::Row(index)) => *index,
            Some(Item::Heading(_)) | None => return PageAction::None,
        };
        match self.rows[index].kind {
            RowKind::Number { .. } => {
                self.edit = Some(Edit {
                    row: index,
                    text: String::new(),
                    error: None,
                });
                PageAction::None
            }
            RowKind::Buttons(_) => self.press(),
            RowKind::Pin => PageAction::None,
            RowKind::Toggle | RowKind::Choice(_) | RowKind::NamedChoice(_) => self.change(Dir::Enter),
        }
    }

    /// Applies `dir` to the highlighted row and returns the change. Nothing on headings and actions.
    fn change(&mut self, dir: Dir) -> PageAction {
        let Some(&Item::Row(index)) = self.items.get(self.cursor) else {
            return PageAction::None;
        };
        let row = &mut self.rows[index];
        let value = next_value(row, &row.value, dir);
        row.value = value.clone();
        PageAction::Change {
            id: row.id.clone(),
            value,
        }
    }

    /// `s`: saves the highlighted row when it has a save key.
    fn save(&self) -> PageAction {
        let Some(&Item::Row(index)) = self.items.get(self.cursor) else {
            return PageAction::None;
        };
        let row = &self.rows[index];
        match &row.save {
            Some(key) => PageAction::Save {
                id: row.id.clone(),
                save: key.clone(),
                value: row.value.clone(),
            },
            None => PageAction::None,
        }
    }

    /// The save-all action: every row with a save key and its current value.
    fn save_all(&self) -> PageAction {
        let entries = self
            .rows
            .iter()
            .filter_map(|row| row.save.as_ref().map(|key| (key.clone(), row.value.clone())))
            .collect();
        PageAction::SaveAll { entries }
    }

    /// Keys while a number edit is open: digits, `-` and `.` are typed, Backspace deletes, Enter applies, Esc cancels.
    /// Every other key is ignored, so Esc only cancels the edit and does not close the page.
    fn edit_key(&mut self, key: KeyEvent) -> PageAction {
        let plain = !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let Some(edit) = self.edit.as_mut() else {
            return PageAction::None;
        };
        match key.code {
            KeyCode::Esc => {
                self.edit = None;
                PageAction::None
            }
            KeyCode::Enter => self.apply_edit(),
            KeyCode::Backspace => {
                edit.text.pop();
                edit.error = None;
                PageAction::None
            }
            KeyCode::Char(c) if plain && (c.is_ascii_digit() || c == '-' || c == '.') => {
                edit.text.push(c);
                edit.error = None;
                PageAction::None
            }
            _ => PageAction::None,
        }
    }

    /// Enter in an edit: applies the typed number when it is in range, else keeps the edit open with an error.
    fn apply_edit(&mut self) -> PageAction {
        let Some(edit) = self.edit.as_mut() else {
            return PageAction::None;
        };
        let row = &mut self.rows[edit.row];
        let Some(value) = parse_number(row, &edit.text) else {
            let fraction = matches!(row.kind, RowKind::Number { whole: true, .. })
                && edit.text.parse().is_ok_and(|typed: f64| typed.fract() != 0.0);
            edit.error = Some(if fraction {
                // Short: the tab's column is narrow, and this is the whole of what to do about it.
                format!("Whole numbers only, {}", range_text(row))
            } else {
                format!(
                    "{} must be a number from {}, got \"{}\"",
                    row.label,
                    range_text(row),
                    edit.text
                )
            });
            return PageAction::None;
        };
        let value = number_value(value);
        row.value = value.clone();
        let id = row.id.clone();
        self.edit = None;
        PageAction::Change { id, value }
    }
}

/// The accepted range of a number row as text, for the error line: `0 to 100`, `-∞ to ∞` for no bound.
pub(super) fn range_text(row: &SettingRow) -> String {
    match row.kind {
        RowKind::Number { min, max, .. } => {
            let bound = |b: Option<f64>, open: &str| b.map_or_else(|| open.to_owned(), |v| v.to_string());
            format!("{} to {}", bound(min, "-∞"), bound(max, "∞"))
        }
        _ => String::new(),
    }
}
