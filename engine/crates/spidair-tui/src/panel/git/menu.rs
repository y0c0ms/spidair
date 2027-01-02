//! The Git tab's popup menus: a short list of verbs drawn over the list at the row that opened it (`m` on a branch or a
//! stash row, or a right click). One row a verb with its key. `j`/`k` or the arrows move the cursor, `enter` runs the
//! cursor's verb, the verb's key runs it at once, and `esc` or a click outside closes the menu.
//!
//! The menu is generic over the verb it carries; the tab maps the verb to what it does (see `branch_ops`).

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use crate::theme::{Theme, Token};

/// One verb of a menu: the key that runs it, the label the menu shows and the value the tab acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Item<T> {
    /// The key that runs the verb from the menu.
    pub(super) key: char,
    /// The label, as the menu shows it.
    pub(super) label: &'static str,
    /// What the tab does for the verb.
    pub(super) value: T,
}

/// An open menu: its verbs, the cursor and the screen cell it opened at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Menu<T> {
    /// The verbs, top to bottom.
    pub(super) items: Vec<Item<T>>,
    /// The verb the cursor is on.
    pub(super) cursor: usize,
    /// The cell the menu opened at (the row's left edge, or the right click).
    pub(super) at: Position,
}

impl<T: Clone> Menu<T> {
    /// A menu over `items`, with the cursor on the first verb.
    pub(super) fn new(items: Vec<Item<T>>, at: Position) -> Self {
        Self { items, cursor: 0, at }
    }

    /// The verb whose key is `key`, if the menu has one.
    pub(super) fn by_key(&self, key: char) -> Option<&Item<T>> {
        self.items.iter().find(|item| item.key == key)
    }

    /// The rectangle the menu takes inside `area`: as wide as its longest label, one row a verb, moved in from the edges.
    pub(super) fn rect(&self, area: Rect) -> Rect {
        let wanted = self.items.iter().map(|item| item.label.width() + 6).max().unwrap_or(0);
        let width = u16::try_from(wanted).unwrap_or(u16::MAX).min(area.width);
        let height = u16::try_from(self.items.len()).unwrap_or(u16::MAX).min(area.height);
        let x = self.at.x.min(area.right().saturating_sub(width)).max(area.x);
        let y = self.at.y.min(area.bottom().saturating_sub(height)).max(area.y);
        Rect::new(x, y, width, height)
    }

    /// The index of the verb drawn at screen row `row`, when the menu's rectangle (inside `area`) covers it.
    pub(super) fn item_at(&self, area: Rect, position: Position) -> Option<usize> {
        let rect = self.rect(area);
        if !rect.contains(position) {
            return None;
        }
        let index = usize::from(position.y - rect.y);
        (index < self.items.len()).then_some(index)
    }

    /// Draws the menu over `area`: the cursor's verb on the selection colour, each row `key  label`.
    pub(super) fn draw(&self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        let rect = self.rect(area);
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        for (index, item) in self.items.iter().enumerate().take(usize::from(rect.height)) {
            let y = rect.y + u16::try_from(index).unwrap_or(0);
            let base = if index == self.cursor {
                theme.bg(Token::SelectedBg)
            } else {
                Style::default()
            };
            // Padded to the full width, so the list under the menu does not show through.
            let text = format!(
                "{:<width$}",
                format!(" {}  {}", item.key, item.label),
                width = usize::from(rect.width)
            );
            buf.set_stringn(
                rect.x,
                y,
                &text,
                usize::from(rect.width),
                base.patch(theme.fg(Token::Text)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(at: Position) -> Menu<&'static str> {
        Menu::new(
            vec![
                Item {
                    key: 'c',
                    label: "checkout",
                    value: "checkout",
                },
                Item {
                    key: 'd',
                    label: "delete",
                    value: "delete",
                },
            ],
            at,
        )
    }

    #[test]
    fn a_key_finds_its_verb_and_an_unknown_key_finds_none() {
        let menu = menu(Position::new(0, 0));
        assert_eq!(menu.by_key('d').map(|item| item.value), Some("delete"));
        assert!(menu.by_key('x').is_none());
    }

    #[test]
    fn the_menu_opens_at_the_cell_and_moves_in_from_the_edge() {
        let area = Rect::new(0, 0, 20, 10);
        let inside = menu(Position::new(2, 3)).rect(area);
        assert_eq!((inside.x, inside.y), (2, 3));
        let edge = menu(Position::new(19, 9)).rect(area);
        assert!(
            edge.right() <= area.right() && edge.bottom() <= area.bottom(),
            "kept on screen: {edge:?}"
        );
    }

    #[test]
    fn a_click_on_a_verb_row_finds_the_verb_and_one_outside_finds_none() {
        let area = Rect::new(0, 0, 30, 10);
        let menu = menu(Position::new(4, 2));
        assert_eq!(menu.item_at(area, Position::new(5, 3)), Some(1));
        assert_eq!(menu.item_at(area, Position::new(0, 0)), None);
    }
}
