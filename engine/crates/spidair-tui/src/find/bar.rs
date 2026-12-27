//! The bar's row: the search icon, the query field, the counter, the `^`/`v` steps and `Done`.

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use unicode_segmentation::UnicodeSegmentation;

use crate::prompt_frame::icons::IconMode;
use crate::text::{self, slice_or_empty};
use crate::theme::{Theme, Token};

/// Columns between the field and the right group, and between its parts.
const GAP: u16 = 2;
/// The query field keeps at least this many columns, or the next part of the right group is dropped (a narrow screen
/// keeps the query and loses `Done` first, then the steps, then the counter).
const MIN_FIELD: u16 = 8;
/// The step buttons and `Done`, as drawn.
const PREV: &str = "^";
const NEXT: &str = "v";
const DONE: &str = "Done";

/// A clickable part of the bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// `^`: the previous match.
    Previous,
    /// `v`: the next match.
    Next,
    /// `Done`: close the bar.
    Done,
}

/// The find bar: the query, its caret and the cells of the last render. See the [module docs](self).
#[derive(Debug, Clone, Default)]
pub struct Bar {
    query: String,
    /// The caret's index into the query, in `char`s.
    caret: usize,
    /// The view is still reading what it searches: the counter says so (see [`Bar::set_reading`]).
    reading: bool,
    /// The query field's cells at the last render.
    field: Rect,
    /// The columns of the query scrolled out on the field's left at the last render: a query wider than the field shows the
    /// part its caret is in.
    scrolled: usize,
    /// Where the steps and `Done` were drawn (an empty rect when the row was too narrow for them).
    prev: Rect,
    next: Rect,
    done: Rect,
}

impl Bar {
    /// An empty bar with its caret at the start.
    pub fn new() -> Self {
        Self::default()
    }

    /// The query as typed.
    pub fn text(&self) -> &str {
        &self.query
    }

    /// Whether the counter says `reading history…` instead of a count: the view has to read older history before it can
    /// search it, and that takes a moment on a long session.
    pub fn set_reading(&mut self, on: bool) {
        self.reading = on;
    }

    /// Inserts `c` at the caret, which moves past it. True: the query changed.
    pub fn type_char(&mut self, c: char) -> bool {
        let at = self.byte_caret();
        self.query.insert(at, c);
        self.caret += 1;
        true
    }

    /// Deletes the character before the caret; false at the start (or on an empty query) and for every move below,
    /// which asks for a redraw but not for a new search.
    pub fn backspace(&mut self) -> bool {
        if self.caret == 0 {
            return false;
        }
        self.caret -= 1;
        let at = self.byte_caret();
        self.query.remove(at);
        true
    }

    /// Deletes the character under the caret.
    pub fn delete(&mut self) -> bool {
        if self.caret >= self.query.chars().count() {
            return false;
        }
        let at = self.byte_caret();
        self.query.remove(at);
        true
    }

    /// Moves the caret one character left.
    pub fn left(&mut self) -> bool {
        self.caret = self.caret.saturating_sub(1);
        false
    }

    /// Moves the caret one character right.
    pub fn right(&mut self) -> bool {
        self.caret = (self.caret + 1).min(self.query.chars().count());
        false
    }

    /// Moves the caret to the start of the query.
    pub fn home(&mut self) -> bool {
        self.caret = 0;
        false
    }

    /// Moves the caret past the end of the query.
    pub fn end(&mut self) -> bool {
        self.caret = self.query.chars().count();
        false
    }

    /// Draws the bar into the one-row `area`. `found` is the counter's pair: the current match (1-based, 0 when there
    /// is none) and how many there are.
    pub fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme, mode: IconMode, found: (usize, usize)) {
        self.field = Rect::default();
        self.prev = Rect::default();
        self.next = Rect::default();
        self.done = Rect::default();
        if area.width == 0 || area.height == 0 {
            return;
        }
        let icon = icon(mode);
        let icon_width = u16::try_from(text::width(icon)).unwrap_or(1).max(1);
        buf.set_stringn(
            area.x,
            area.y,
            icon,
            usize::from(area.width),
            Style::new().fg(theme.color(Token::Accent)),
        );
        let (current, total) = found;
        let counter = match (self.query.is_empty(), total) {
            _ if self.reading => "reading history…".to_owned(),
            (true, _) => "0/0".to_owned(),
            (false, 0) => "no matches".to_owned(),
            (false, _) => format!("{current}/{total}"),
        };
        // The counter, the steps and `Done`, in drawing order.
        let parts: [(&str, Option<Button>); 4] = [
            (&counter, None),
            (PREV, Some(Button::Previous)),
            (NEXT, Some(Button::Next)),
            (DONE, Some(Button::Done)),
        ];
        // As much of the right group as the row holds while the query keeps [`MIN_FIELD`] columns.
        let left = icon_width + 1;
        let room = area.width.saturating_sub(left);
        let mut group = 0;
        let mut keep = 0;
        for (label, _) in parts {
            let width = u16::try_from(text::width(label)).unwrap_or(u16::MAX);
            let between = if keep == 0 { 0 } else { GAP };
            if room < group + between + width + GAP + MIN_FIELD {
                break;
            }
            group += between + width;
            keep += 1;
        }
        let between = if keep == 0 { 0 } else { GAP };
        let field = Rect::new(area.x + left, area.y, room.saturating_sub(group + between), 1);
        self.field = field;
        let query = Style::new().fg(theme.color(Token::Text));
        let shown = self.visible(usize::from(field.width)).to_owned();
        buf.set_stringn(field.x, field.y, shown, usize::from(field.width), query);
        let muted = Style::new().fg(theme.color(Token::Muted));
        let mut x = area.x + area.width;
        for (label, button) in parts.into_iter().take(keep).rev() {
            let width = u16::try_from(text::width(label)).unwrap_or(u16::MAX);
            x = x.saturating_sub(width);
            let cells = Rect::new(x, area.y, width, 1);
            let style = match (button, total) {
                (Some(Button::Done), _) => Style::new().fg(theme.color(Token::Accent)),
                (None, 0) if !self.reading => Style::new().fg(theme.color(Token::Error)),
                _ => muted,
            };
            buf.set_stringn(cells.x, cells.y, label, usize::from(width), style);
            match button {
                Some(Button::Previous) => self.prev = cells,
                Some(Button::Next) => self.next = cells,
                Some(Button::Done) => self.done = cells,
                None => {}
            }
            x = x.saturating_sub(GAP);
        }
    }

    /// Where the terminal's caret goes: the query's caret in the field; `None` when the row was too narrow for one.
    pub fn cursor(&self) -> Option<Position> {
        if self.field.width == 0 {
            return None;
        }
        let column = text::width(slice_or_empty(&self.query, ..self.byte_caret())).saturating_sub(self.scrolled);
        let column = u16::try_from(column).unwrap_or(u16::MAX);
        Some(Position::new(
            self.field.x + column.min(self.field.width - 1),
            self.field.y,
        ))
    }

    /// The button at `pos` of the last render; `None` elsewhere on the bar.
    pub fn button_at(&self, pos: Position) -> Option<Button> {
        [
            (self.prev, Button::Previous),
            (self.next, Button::Next),
            (self.done, Button::Done),
        ]
        .into_iter()
        .find_map(|(cells, button)| cells.contains(pos).then_some(button))
    }

    /// The query from the first character shown in a field `width` columns wide: the start is cut until the caret has a cell.
    fn visible(&mut self, width: usize) -> &str {
        let caret = self.byte_caret();
        let start = slice_or_empty(&self.query, ..caret)
            .grapheme_indices(true)
            .map(|(at, _)| at)
            .find(|&at| text::width(slice_or_empty(&self.query, at..caret)) < width)
            .unwrap_or(caret);
        self.scrolled = text::width(slice_or_empty(&self.query, ..start));
        slice_or_empty(&self.query, start..)
    }

    /// The byte offset of the caret in the query.
    fn byte_caret(&self) -> usize {
        self.query
            .char_indices()
            .nth(self.caret)
            .map_or(self.query.len(), |(at, _)| at)
    }
}

/// The search icon of the icon mode: the Nerd Font magnifier, a unicode one, or `?` in ASCII.
fn icon(mode: IconMode) -> &'static str {
    match mode {
        IconMode::Nerd => "\u{f0349}", // nf-md-magnify
        IconMode::Unicode => crate::prompt_frame::icons::glyphs(mode).find,
        IconMode::Ascii => "?",
    }
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    use super::*;

    /// The bar's row as drawn at `width`, with the counter `found`.
    fn row(bar: &mut Bar, width: u16, found: (usize, usize)) -> String {
        let area = Rect::new(0, 0, width, 1);
        let mut buf = Buffer::empty(area);
        bar.render(area, &mut buf, &Theme::default(), IconMode::Ascii, found);
        let text: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
        text.trim_end().to_owned()
    }

    #[test]
    fn an_empty_bar_counts_nothing_and_keeps_done() {
        let mut bar = Bar::new();
        assert_eq!(row(&mut bar, 40, (0, 0)), "?                        0/0  ^  v  Done");
        assert_eq!(bar.text(), "");
    }

    #[test]
    fn the_counter_follows_the_matches() {
        let mut bar = Bar::new();
        for c in "error".chars() {
            bar.type_char(c);
        }
        assert_eq!(row(&mut bar, 40, (1, 25)), "? error                 1/25  ^  v  Done");
        assert_eq!(row(&mut bar, 40, (0, 0)), "? error           no matches  ^  v  Done");
    }

    /// A narrow row loses `Done` first, then the steps, then the counter; the query keeps its field.
    #[test]
    fn a_narrow_row_keeps_the_query() {
        let mut bar = Bar::new();
        for c in "fix".chars() {
            bar.type_char(c);
        }
        assert_eq!(row(&mut bar, 30, (2, 7)), "? fix          2/7  ^  v  Done");
        assert_eq!(row(&mut bar, 27, (2, 7)), "? fix       2/7  ^  v  Done");
        assert_eq!(row(&mut bar, 26, (2, 7)), "? fix            2/7  ^  v");
        assert_eq!(row(&mut bar, 20, (2, 7)), "? fix         2/7  ^");
        assert_eq!(row(&mut bar, 14, (2, 7)), "? fix");
        assert_eq!(row(&mut bar, 10, (2, 7)), "? fix");
        // Two cells: the end of the query and its caret.
        assert_eq!(row(&mut bar, 4, (2, 7)), "? x");
        bar.home();
        assert_eq!(row(&mut bar, 4, (2, 7)), "? fi");
    }

    /// A bar holding `text`, its caret at the end, rendered at 40 columns so [`Bar::cursor`] has a field.
    fn bar_with(text: &str) -> Bar {
        let mut bar = Bar::new();
        for c in text.chars() {
            bar.type_char(c);
        }
        row(&mut bar, 40, (0, 0));
        bar
    }

    #[test]
    fn the_caret_moves_in_the_query() {
        let mut bar = bar_with("ab");
        assert_eq!(bar.cursor(), Some(Position::new(4, 0)));
        assert!(!bar.left());
        assert_eq!(bar.cursor(), Some(Position::new(3, 0)));
        assert!(!bar.home());
        assert_eq!(bar.cursor(), Some(Position::new(2, 0)));
        for x in [3, 4, 4] {
            assert!(!bar.right(), "a caret move is no new search");
            assert_eq!(bar.cursor(), Some(Position::new(x, 0)));
        }
        assert!(!bar.home());
        assert!(!bar.end());
        assert_eq!(bar.cursor(), Some(Position::new(4, 0)));
    }

    #[test]
    fn the_query_edits_at_the_caret() {
        let mut bar = bar_with("ab");
        assert!(bar.backspace());
        assert_eq!(bar.text(), "a");
        assert!(bar.type_char('c'));
        assert_eq!(bar.text(), "ac");
        assert!(!bar.left());
        assert!(bar.delete());
        assert_eq!(bar.text(), "a");
        assert!(!bar.delete());
        assert!(bar.backspace());
        assert_eq!(bar.text(), "");
        assert!(!bar.backspace());
    }

    #[test]
    fn the_buttons_are_where_they_were_drawn() {
        let mut bar = Bar::new();
        let width = 40;
        let last = row(&mut bar, width, (1, 2));
        assert!(last.ends_with(DONE));
        let done = width - u16::try_from(DONE.len()).unwrap_or(0);
        assert_eq!(bar.button_at(Position::new(done, 0)), Some(Button::Done));
        assert_eq!(bar.button_at(Position::new(done - GAP - 1, 0)), Some(Button::Next));
        assert_eq!(
            bar.button_at(Position::new(done - 2 * (GAP + 1), 0)),
            Some(Button::Previous)
        );
        assert_eq!(bar.button_at(Position::new(2, 0)), None);
        assert_eq!(bar.button_at(Position::new(2, 1)), None);
    }

    #[test]
    fn the_unicode_and_nerd_modes_have_their_own_icon() {
        let area = Rect::new(0, 0, 20, 1);
        for (mode, glyph) in [
            (IconMode::Nerd, "\u{f0349}"),
            (IconMode::Unicode, "?"),
            (IconMode::Ascii, "?"),
        ] {
            let mut buf = Buffer::empty(area);
            Bar::new().render(area, &mut buf, &Theme::default(), mode, (0, 0));
            assert_eq!(buf[(0, 0)].symbol(), glyph);
        }
    }

    /// A query longer than its field shows the part the caret is in, cut before the gap, with the caret on the field's
    /// last cell.
    #[test]
    fn a_long_query_leaves_the_gap_before_the_counter() {
        let mut bar = bar_with("abcdefghijklmnop");
        assert_eq!(row(&mut bar, 30, (2, 7)), "? ghijklmnop   2/7  ^  v  Done");
        assert_eq!(bar.cursor(), Some(Position::new(12, 0)));
    }

    #[test]
    fn the_bar_says_it_is_reading_until_it_is_done() {
        let mut bar = bar_with("fix");
        bar.set_reading(true);
        assert_eq!(row(&mut bar, 40, (0, 0)), "? fix       reading history…  ^  v  Done");
        bar.set_reading(false);
        assert_eq!(row(&mut bar, 40, (0, 0)), "? fix             no matches  ^  v  Done");
    }

    /// Only a search that found nothing is an error; one still reading is not. `Done` stands out from the steps.
    #[test]
    fn the_colours_of_the_counter_and_the_buttons() {
        let theme = Theme::default();
        let area = Rect::new(0, 0, 40, 1);
        // The last cell of the counter, whatever it says, then `^` and `Done`.
        for (reading, found, counter) in [
            (false, (0, 0), Token::Error),
            (false, (1, 25), Token::Muted),
            (true, (0, 0), Token::Muted),
        ] {
            let mut bar = bar_with("fix");
            bar.set_reading(reading);
            let mut buf = Buffer::empty(area);
            bar.render(area, &mut buf, &theme, IconMode::Ascii, found);
            let drawn = [27_u16, 30, 36].map(|x| buf[(x, 0)].fg);
            let expected = [counter, Token::Muted, Token::Accent].map(|token| theme.color(token));
            assert_eq!(drawn, expected, "reading: {reading}, found: {found:?}");
        }
    }

    #[test]
    fn a_bar_without_a_row_draws_nothing_over_the_row_below() {
        let mut bar = bar_with("fix");
        let row = Rect::new(0, 0, 20, 1);
        let mut buf = Buffer::empty(row);
        bar.render(
            Rect::new(0, 0, 20, 0),
            &mut buf,
            &Theme::default(),
            IconMode::Ascii,
            (0, 0),
        );
        assert_eq!(buf, Buffer::empty(row));
        assert_eq!(bar.cursor(), None);
    }
}
