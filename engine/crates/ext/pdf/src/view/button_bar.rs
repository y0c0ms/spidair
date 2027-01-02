//! The buttons under the page: every action of the tab as it is now, each with its key, clicked as well as typed. A click
//! presses the button's key, so the two cannot differ. Also the page counter and its entry field.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use spidair_tui::theme::{Theme, Token};
use unicode_width::UnicodeWidthStr;

use super::PdfView;
use crate::toolbar::Mode;
use spidair_pdf::annot::Shape;

/// The lowest body that has room for the buttons beside a page.
const MIN_BODY_HEIGHT: u16 = 8;
/// A page number has no more digits.
const MAX_PAGE_DIGITS: usize = 6;

/// What is clicked besides the page and the toolbar, and the field the counter opens.
#[derive(Default)]
pub(super) struct Clickable {
    /// The cells of `Comment` and `OK` beside a marked selection, as last drawn.
    pub quote: Option<[Rect; 2]>,
    /// The buttons under the page with their keys, as last drawn.
    pub bar: Vec<(Rect, KeyEvent)>,
    /// The page number being typed after a click on the counter, or `g`.
    pub page_entry: Option<String>,
}

impl Clickable {
    /// Before a draw: nothing is drawn yet.
    pub(super) fn clear_hits(&mut self) {
        self.quote = None;
        self.bar.clear();
    }
}

/// One button: what it says (its key last) and the key a click presses.
struct Button {
    text: String,
    key: KeyEvent,
}

fn button(text: impl Into<String>, code: KeyCode) -> Button {
    Button {
        text: format!(" {} ", text.into()),
        key: KeyEvent::new(code, KeyModifiers::NONE),
    }
}

fn letter(text: &str, key: char) -> Button {
    button(format!("{text} {key}"), KeyCode::Char(key))
}

fn enter(text: &str) -> Button {
    button(format!("{text} ⏎"), KeyCode::Enter)
}

fn esc(text: &str) -> Button {
    button(format!("{text} esc"), KeyCode::Esc)
}

fn colours() -> impl Iterator<Item = Button> {
    ('1'..='8').map(|c| button(format!("colour {c}"), KeyCode::Char(c)))
}

fn mark_buttons(shape: &Shape) -> Vec<Button> {
    let mut all = vec![
        letter("Delete", 'd'),
        esc("Done"),
        button("move ←", KeyCode::Left),
        button("↑", KeyCode::Up),
        button("↓", KeyCode::Down),
        button("→", KeyCode::Right),
        letter("wider", '+'),
        letter("thinner", '-'),
    ];
    all.extend(colours());
    match shape {
        Shape::Rect { .. } | Shape::Ellipse { .. } => all.push(letter("Fill", 'f')),
        Shape::Text { .. } => all.push(enter("Edit text")),
        _ => {}
    }
    all
}

impl PdfView {
    fn buttons(&self) -> Vec<Button> {
        if self.pages.is_empty() {
            return Vec::new();
        }
        if self.typing.is_some() {
            let mut new_line = button("New line alt+⏎", KeyCode::Enter);
            new_line.key.modifiers = KeyModifiers::ALT;
            return vec![enter("Keep"), new_line, esc("Drop")];
        }
        if self.shapes.is_open() {
            return vec![esc("Close")];
        }
        if self.confirm_signed.is_some() {
            return vec![letter("Save anyway", 'w'), esc("Cancel")];
        }
        if self.hex_entry.is_some() {
            return vec![enter("Set colour"), esc("Cancel")];
        }
        let page = self.current_page + 1;
        let count = self.pages.len();
        if let Some(typed) = &self.clickable.page_entry {
            let field = button(format!("page {typed}_ / {count}"), KeyCode::Enter);
            return vec![field, enter("Go"), esc("Cancel")];
        }
        let mut all = vec![
            button("‹ ,", KeyCode::Char(',')),
            button(format!("page {page} / {count} g"), KeyCode::Char('g')),
            button(". ›", KeyCode::Char('.')),
        ];
        // Where `+` and `-` are a width, the zoom keeps its keys with ctrl.
        let widths = self.marks.selected().is_some() || self.mode == Mode::Pen;
        for (text, key) in [("zoom -", '-'), ("zoom +", '=')] {
            let mut zoom = button(text, KeyCode::Char(key));
            if widths {
                zoom.text = format!(" zoom ctrl{} ", if key == '=' { '+' } else { key });
                zoom.key.modifiers = KeyModifiers::CONTROL;
            }
            all.push(zoom);
        }
        let mut fit = button("fit ctrl0", KeyCode::Char('0'));
        fit.key.modifiers = KeyModifiers::CONTROL;
        all.push(fit);
        all.extend(self.state_buttons());
        all.extend([letter("Undo", 'u'), letter("Redo", 'U')]);
        if self.marks.unsaved() > 0 {
            all.push(letter("Save", 'w'));
        }
        if !(self.picker_open || self.marks.all().is_empty() && self.highlights.is_empty()) {
            all.push(letter("Copy with marks", 'x'));
        }
        all
    }

    /// The buttons of what has the keys now: a selected mark, a proposed change, else the mode.
    fn state_buttons(&self) -> Vec<Button> {
        if let Some(mark) = self.marks.selected() {
            return mark_buttons(&mark.shape);
        }
        if self.word_hint().is_some() {
            let decide = [letter("Accept", 'y'), letter("Refuse", 'n')];
            return decide
                .into_iter()
                .chain([letter("Previous", '['), letter("Next", ']')])
                .collect();
        }
        match self.mode {
            Mode::Scroll => {
                let mut all = vec![letter("Text", 't'), enter("Send page"), letter("Open", 'o')];
                let marked = !self.marks.all().is_empty();
                all.extend(marked.then(|| button("Select mark tab", KeyCode::Tab)));
                all
            }
            Mode::Highlight => self.highlight_buttons(),
            Mode::Pen if self.picker_open => {
                let width = [letter("wider", '+'), letter("thinner", '-'), letter("custom", 'x')];
                [letter("Colours", 'c')]
                    .into_iter()
                    .chain(colours())
                    .chain(width)
                    .collect()
            }
            Mode::Pen => vec![letter("Colours", 'c')],
            Mode::Shapes => vec![letter("Fill", 'f')],
            Mode::Erase => Vec::new(),
        }
    }

    fn highlight_buttons(&self) -> Vec<Button> {
        let mut all = vec![letter("line down", 'j'), letter("line up", 'k'), letter("Select", 'V')];
        if self.selection().is_some() {
            let on_lines = [("Ask", 'a'), ("Note", 'n'), ("Copy", 'y'), ("Delete", 'd')];
            all.extend(on_lines.map(|(text, key)| letter(text, key)));
        }
        all
    }

    /// The buttons with their cells in rows `width` wide, each row's number from 0.
    fn placed_buttons(&self, width: u16) -> Vec<(u16, u16, Button)> {
        let (mut x, mut row) = (0_u16, 0_u16);
        let mut placed = Vec::new();
        for button in self.buttons() {
            let wide = u16::try_from(button.text.width()).unwrap_or(u16::MAX).min(width);
            if x > 0 && x.saturating_add(wide) > width {
                (x, row) = (0, row + 1);
            }
            placed.push((x, row, button));
            x = x.saturating_add(wide + 1);
        }
        placed
    }

    /// The rows the buttons take in `body`.
    pub(super) fn button_rows(&self, body: Rect) -> u16 {
        if body.height < MIN_BODY_HEIGHT {
            return 0;
        }
        let rows = self.placed_buttons(body.width).last().map_or(0, |(_, row, _)| row + 1);
        // A narrow, low column keeps most of its rows for the page.
        rows.min(body.height / 3)
    }

    /// Draws the buttons in the rows over the hint row and keeps their cells for a click.
    pub(super) fn draw_buttons(&mut self, body: Rect, buf: &mut Buffer, theme: &Theme) {
        self.clickable.bar.clear();
        let rows = self.button_rows(body);
        if rows == 0 {
            return;
        }
        let top = body.bottom() - 1 - rows;
        let surface = theme.bg(Token::SelectedBg);
        for (x, row, button) in self.placed_buttons(body.width) {
            if row >= rows {
                break;
            }
            let wide = u16::try_from(button.text.width()).unwrap_or(u16::MAX).min(body.width);
            let area = Rect::new(body.x + x, top + row, wide, 1);
            let mut style = theme.fg(Token::Text).patch(surface);
            if button.key.code == KeyCode::Char('g') {
                style = theme.fg(Token::Accent).patch(surface).add_modifier(Modifier::BOLD);
            }
            buf.set_stringn(area.x, area.y, &button.text, usize::from(wide), style);
            self.clickable.bar.push((area, button.key));
        }
    }

    /// The key of the button at the cell.
    pub(super) fn button_at(&self, column: u16, row: u16) -> Option<KeyEvent> {
        let at = Position::new(column, row);
        self.clickable
            .bar
            .iter()
            .find(|(area, _)| area.contains(at))
            .map(|&(_, key)| key)
    }

    /// Goes to the top of page `page` (from 0), or the last one.
    fn go_to_page(&mut self, page: usize) {
        self.goto_y = 0.0;
        self.goto = Some(page.min(self.pages.len().saturating_sub(1)));
    }

    /// `,` and `.`: the page before and the page after.
    pub(super) fn turn_page(&mut self, forward: bool) {
        // From where a turn not yet drawn goes, so that two presses turn two pages.
        let from = self.goto.unwrap_or(self.current_page);
        let page = if forward { from + 1 } else { from.saturating_sub(1) };
        self.go_to_page(page);
    }

    /// A key while the page number is typed: digits, then enter jumps there; esc leaves the page as it is.
    pub(super) fn page_entry_key(&mut self, key: KeyEvent) {
        let Some(typed) = self.clickable.page_entry.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Char(c) if c.is_ascii_digit() && typed.len() < MAX_PAGE_DIGITS => typed.push(c),
            KeyCode::Backspace => {
                typed.pop();
            }
            KeyCode::Esc => self.clickable.page_entry = None,
            KeyCode::Enter => {
                // With no number typed, the first page: `g` then enter.
                if let Some(typed) = self.clickable.page_entry.take() {
                    self.go_to_page(typed.parse::<usize>().unwrap_or(1).saturating_sub(1));
                }
            }
            _ => {}
        }
    }
}

// Its tests talk to the fake helper, a shell script, which only unix runs.
#[cfg(test)]
#[cfg(unix)]
#[path = "button_bar_tests.rs"]
mod tests;
