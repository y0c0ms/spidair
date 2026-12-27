//! The edit buffer: the crate's single seam onto `rat-text`.
//!
//! [`Area`] wraps a `rat_text::text_area::TextAreaState` — a ropey text buffer with a grapheme cursor, a selection
//! and an undo stack — and is what the edit pane, the notes input row and the commit box all edit through. One
//! dependency surface is the point: the area hands out `usize` lines and columns, our own [`KeyOutcome`] and
//! [`AreaStyle`] and plain ratatui types, so no caller ever names a rat-text type and replacing the widget is a
//! change to this file only.
//!
//! The mapping onto rat-text 3.x: [`Area::new`] / [`Area::with_text`] → `TextAreaState::new` + `set_text` (which
//! drops the undo stack and the scroll position), [`Area::line_count`] → `rope().len_lines` (the rope's own count,
//! which counts the empty row a final newline starts; [`Area::text_lines`] is the count the operator sees),
//! [`Area::cursor_line`] /
//! [`Area::cursor_column`] → `cursor().y` / `.x` (a grapheme index within the line, not a byte offset),
//! [`Area::handle_key`] → `handle_events`, or `handle_readonly_events` while the area is read-only,
//! [`Area::scroll_by`] / [`Area::scroll_top`] → the vertical part of `offset` / `set_offset`,
//! [`Area::select_span`] → `set_selection` (byte offsets in, grapheme columns), [`Area::cursor_screen`]
//! → `pos_to_screen` of the layout the last [`Area::render`] cached, and [`Area::render`] → the `TextArea` widget
//! with a line-number gutter of our own. `TextAreaState` keeps a focus flag and handles keys only while it is set,
//! so a new area turns it on; the area is always the focused widget when a caller routes keys to it.
//!
//! The cursor is drawn as a reverse-video cell (`cursor::CursorType::RenderedCursor`) rather than moving the
//! terminal cursor, which stays with the prompt. Text does not soft-wrap: one row is one line and a long line is
//! clipped at the right edge. The line ending is `\n` on every platform, so text read from a file and written back
//! is byte-identical, whatever the platform.
//!
//! A line ends at `\n` or a CRLF. rat-text's rope also ends one at a lone CR, VT, FF, NEL, U+2028 and U+2029, which the rest
//! of rat-text does not know (its `unicode_lines` feature misses the wrapping): it panics on a text that has one. So the
//! buffer holds a stand-in for each of them ([`held`]), [`Area::text`] gives the real one back, and a frame shows `¶`.
//!
//! **Syntax colours** ([`Area::set_language`]) come from the same engine as the transcript's code blocks
//! (`crate::highlight`). The buffer owns the parse tree and keeps it current from one edit to the next (`set_text`,
//! `handle_key`, `handle_paste`, `undo`/`redo`, `edit_line` all mark the text stale), and a frame colours only the rows
//! it draws: [`Area::render`] asks the syntax for the byte range of the visible rows, hands rat-text one style range
//! per coloured run (`TextAreaState::set_styles`) and the widget patches those styles onto the text's own, so the
//! selection and the cursor keep the styles they have.

use std::borrow::Cow;
use std::ops::Range;

use crossterm::event::{Event, KeyCode, KeyEvent};
use rat_text::TextPosition;
use rat_text::TextRange;
use rat_text::cursor::{CursorType, set_cursor_type};
use rat_text::event::TextOutcome;
use rat_text::text_area::{TextArea, TextAreaState, TextWrap, handle_events, handle_readonly_events};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use ratatui::widgets::StatefulWidget;
use unicode_segmentation::UnicodeSegmentation;

use crate::highlight::{Plain, Shades, Syntax};
use crate::theme::{Theme, Token};

/// Columns a tab occupies in a new area.
const TAB_WIDTH: u32 = 4;
/// The characters the rope takes for a line end and rat-text does not, each with the private-use character that stands for it
/// in the buffer (see the [module docs](self)). The CR of a CRLF is not one of them.
const HELD: [(char, char); 6] = [
    ('\r', '\u{10ff0d}'),
    ('\u{b}', '\u{10ff0b}'),
    ('\u{c}', '\u{10ff0c}'),
    ('\u{85}', '\u{10ff85}'),
    ('\u{2028}', '\u{10ff28}'),
    ('\u{2029}', '\u{10ff29}'),
];
/// What a frame shows for a held line end.
const HELD_MARK: &str = "¶";
/// The narrowest line-number gutter: one digit and the space after it.
const MIN_GUTTER: u16 = 2;

/// What a key did to an [`Area`], so the caller knows whether to redraw and mark its buffer dirty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    /// The area does not know the key; the caller's own binding still applies.
    Ignored,
    /// The area consumed the key without changing anything visible.
    Used,
    /// The text, the selection or the cursor changed: redraw and mark the buffer dirty.
    Edited,
}

/// What an [`Area`] draws with: the text, the cursor, the selection and the line-number gutter.
#[derive(Debug, Clone, PartialEq)]
pub struct AreaStyle {
    /// The text itself.
    pub text: Style,
    /// The cursor cell; reverse video, so the line's own colour shows through.
    pub cursor: Style,
    /// The selection; patched onto [`text`](Self::text).
    pub selection: Style,
    /// Draw a line-number gutter left of the text.
    pub line_numbers: bool,
    /// The numbers in that gutter.
    pub line_number_style: Style,
    /// The code colours of the theme.
    pub(crate) shades: Shades,
}

impl AreaStyle {
    /// The styles of `theme`: `text` for the text, `muted` for the line numbers, `selectedBg` for the selection and
    /// reverse video for the cursor. No colour is invented here and none is hard-coded.
    pub fn from_theme(theme: &Theme) -> Self {
        Self {
            text: theme.fg(Token::Text),
            cursor: Style::new().add_modifier(Modifier::REVERSED),
            selection: theme.bg(Token::SelectedBg),
            line_numbers: true,
            line_number_style: theme.fg(Token::Muted),
            shades: Shades::new(theme),
        }
    }
}

impl Default for AreaStyle {
    /// The built-in theme's styles; the notes input row and the commit box turn the gutter off.
    fn default() -> Self {
        Self::from_theme(&Theme::default())
    }
}

/// A multi-line edit buffer — or, with [`set_single_line`](Self::set_single_line), one line. See the
/// [module docs](self).
#[derive(Debug)]
pub struct Area {
    state: TextAreaState,
    read_only: bool,
    single_line: bool,
    /// The syntax colours of the text; plain until [`Area::set_language`].
    syntax: Syntax,
    /// The buffer changed since the syntax last took its text.
    stale: bool,
    /// Bumped by every change to the text, so a frame can tell whether the styles it set are still the right ones.
    generation: u64,
    /// The generation, the first line and the rows of the styles the state holds now; `None`: set them again.
    painted: Option<(u64, usize, u16)>,
    /// The colours those styles refer to, by index: what the widget is told to draw them with.
    colours: Vec<Color>,
}

impl Area {
    /// An empty area with the cursor at the start, the undo stack ready and `\n` line endings.
    pub fn new() -> Self {
        // The pane never takes the terminal cursor from the prompt, so the cursor is a rendered cell.
        set_cursor_type(CursorType::RenderedCursor);
        let mut state = TextAreaState::new();
        state.set_newline("\n");
        state.set_tab_width(TAB_WIDTH);
        state.focus.set(true);
        Self {
            state,
            read_only: false,
            single_line: false,
            syntax: Syntax::new(None, ""),
            stale: false,
            generation: 0,
            painted: None,
            colours: Vec::new(),
        }
    }

    /// An area holding `text`, with the cursor at the start.
    pub fn with_text(text: &str) -> Self {
        let mut area = Self::new();
        area.set_text(text);
        area
    }

    /// Replaces the whole text: the undo stack and the scroll position are dropped and the cursor goes to the start.
    pub fn set_text(&mut self, text: &str) {
        self.state.set_text(held(text));
        self.changed();
    }

    /// Colours the text as `lang` from now on: a grammar name or a file extension (`rs`, `py`, `ts`, `md`, `sh`,
    /// `diff`, `json`). `None` leaves it plain, as does a name no grammar knows. Only foreground colours are taken, and
    /// only of the rows a frame draws ([`Area::render`]).
    pub fn set_language(&mut self, lang: Option<&str>) {
        self.syntax = Syntax::new(lang, &self.state.text());
        self.stale = false;
        self.touched();
    }

    /// What the pane should say about a text that is drawn plain because of its size (`plain: large file`); `None`
    /// when it is coloured, or plain for a name no grammar knows (there is nothing to say then).
    pub fn plain_note(&self) -> Option<&'static str> {
        self.syntax.plain().and_then(Plain::note)
    }

    /// How many times the syntax parsed the text: one per change and none per frame. For the tests.
    #[cfg(test)]
    pub(crate) fn parses(&self) -> usize {
        self.syntax.parses
    }

    /// The text changed: the syntax takes it again before the next frame, which sets the styles again.
    fn changed(&mut self) {
        self.stale = true;
        self.touched();
    }

    /// The styles of the state are out of date: the next frame sets them again for the rows it draws.
    fn touched(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.painted = None;
    }

    /// The whole text, byte for byte as it was set or typed.
    pub fn text(&self) -> String {
        given_back(self.state.text())
    }

    /// A counter of the changes to the text: two reads of it are the same text exactly when it did not move.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Selects the text from byte `start` to byte `end` of `line` (0-based, one line), with the cursor at its start and
    /// the line scrolled into view; false when the line is not there. Byte offsets are the caller's (a search knows
    /// them); the grapheme positions the buffer works in are taken here.
    pub fn select_span(&mut self, line: usize, start: usize, end: usize) -> bool {
        let row = u32::try_from(line).unwrap_or(u32::MAX);
        if line >= self.line_count() {
            return false;
        }
        let line = given_back(self.state.rope().line(row as usize).to_string());
        let (Ok(from), Ok(to)) = (
            u32::try_from(graphemes(line.get(..start.min(line.len())).unwrap_or_default())),
            u32::try_from(graphemes(line.get(..end.min(line.len())).unwrap_or_default())),
        ) else {
            return false;
        };
        self.state
            .set_selection(TextPosition::new(to, row), TextPosition::new(from, row))
    }

    /// Replaces line `line` with what `edit` returns for its text, keeping the cursor where it was and one undo step;
    /// false when the area is read-only, the line is not there, or `edit` declines (or returns the text unchanged).
    /// The line's text — indentation included, its line break not — is what `edit` sees, and its result takes the
    /// line's place with the line break kept.
    pub fn edit_line(&mut self, line: usize, edit: impl FnOnce(&str) -> Option<String>) -> bool {
        if self.read_only {
            return false;
        }
        let row = u32::try_from(line).unwrap_or(u32::MAX);
        if row >= self.state.len_lines() {
            return false;
        }
        // `line_at` keeps the line break at the end; the caller edits the text the operator sees, and the selection
        // below covers that text alone, so the break stays where it is.
        let raw = given_back(self.state.line_at(row).into_owned());
        let body = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(&raw);
        let Some(new) = edit(body) else {
            return false;
        };
        if new == body {
            return false;
        }
        let cursor = self.state.cursor();
        let width = self.state.line_width(row);
        self.state.set_selection((0, row), (width, row));
        // Putting text over a selection deletes it and inserts: one step for the two.
        self.state.begin_undo_seq();
        let changed = self.state.insert_str(held(&new));
        self.state.end_undo_seq();
        self.state.set_cursor(cursor, false);
        if changed {
            self.changed();
        }
        changed
    }

    /// Whether the text has nothing in it, without copying it.
    pub fn is_empty(&self) -> bool {
        self.state.rope().len_bytes() == 0
    }

    /// The number of lines of the rope, in O(1): a trailing `\n` ends the last line and also starts an empty one, so
    /// text with a final newline counts one more here than the lines the operator sees ([`Area::text_lines`]).
    ///
    /// This is the count the clamps use, since the cursor can be put on that empty last row; [`Area::text_lines`] is
    /// the one the pane's foot and the gutter take.
    pub fn line_count(&self) -> usize {
        self.state.rope().len_lines()
    }

    /// The number of lines the operator sees, in O(1): text that ends in `\n` does not add an empty line past its
    /// last one (`"a\n"` is one line, not two; an empty area is one empty line). A last line that is empty for
    /// another reason — `"a\n\n"` — is a line like any other. This is what the pane's foot reports and what the
    /// gutter numbers.
    pub fn text_lines(&self) -> usize {
        let lines = self.line_count();
        // The last row is empty exactly when the text ends in a newline (an empty area is that one row itself).
        let after_a_newline = lines > 1 && self.state.rope().line(lines - 1).len_chars() == 0;
        if after_a_newline { lines - 1 } else { lines }
    }

    /// The cursor's line, 0-based.
    pub fn cursor_line(&self) -> usize {
        self.state.cursor().y as usize
    }

    /// The cursor's column, a 0-based grapheme index in the line (not a byte offset).
    pub fn cursor_column(&self) -> usize {
        self.state.cursor().x as usize
    }

    /// Puts the cursor at `line` and `column`, both clamped into the text; the next render scrolls it into view.
    pub fn set_cursor(&mut self, line: usize, column: usize) {
        // rat-text panics on a line past the last one, hence the clamp to `line_count - 1`.
        let line = u32::try_from(line.min(self.line_count().saturating_sub(1))).unwrap_or(u32::MAX);
        let column = u32::try_from(column).unwrap_or(u32::MAX);
        self.state.set_cursor((column, line), false);
    }

    /// Puts the cursor at the start of `line`, clamped to the last line, and scrolls it into view.
    pub fn goto_line(&mut self, line: usize) {
        self.set_cursor(line, 0);
    }

    /// A read-only area takes no text: its keys only move the cursor and the selection.
    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    /// A single-line area (a notes row, the commit box) does not consume `enter`, so the caller reads it as submit.
    pub fn set_single_line(&mut self, single_line: bool) {
        self.single_line = single_line;
    }

    /// Columns a tab occupies, when typed, pasted or drawn; 0 is taken as 1.
    pub fn set_tab_width(&mut self, tabs: usize) {
        let tabs = u32::try_from(tabs.max(1)).unwrap_or(TAB_WIDTH);
        self.state.set_tab_width(tabs);
    }

    /// One undo step; `false` when there is nothing left to undo.
    pub fn undo(&mut self) -> bool {
        let undone = self.state.undo();
        if undone {
            self.changed();
        }
        undone
    }

    /// One redo step; `false` when there is nothing left to redo.
    pub fn redo(&mut self) -> bool {
        let redone = self.state.redo();
        if redone {
            self.changed();
        }
        redone
    }

    /// Puts the cursor and the selection anchor back on a position the text has. rat-text's Right at the end of a
    /// text without a final newline moves the cursor onto a row past its last line (rat-text counts one more line
    /// than the rope holds there), and its `insert_tab` then panics on that position. The cursor goes to the end of
    /// the last line and the selection is dropped, since the anchor may be off the text too.
    fn clamp_cursor(&mut self) {
        if self.on_text(self.state.cursor()) && self.on_text(self.state.anchor()) {
            return;
        }
        let last = self.line_count().saturating_sub(1);
        let last = u32::try_from(last).unwrap_or(u32::MAX);
        let end = self.state.line_width(last);
        self.state.set_cursor((end, last), false);
    }

    /// Puts the top of the view back on a line the text has, when an undo or a delete left it past the end (or past the end
    /// of its line, for a view that starts on a wrapped row). rat-text keeps the old offset and panics on the next key or
    /// draw. The view then goes to the cursor.
    fn clamp_scroll(&mut self) {
        let last = u32::try_from(self.line_count().saturating_sub(1)).unwrap_or(u32::MAX);
        let top = self.state.offset().1;
        let row = top.min(last);
        if top == row && self.state.sub_row_offset() <= self.state.line_width(row) {
            return;
        }
        self.state.set_vertical_offset(row);
        self.state.scroll_cursor_to_visible();
    }

    /// Whether `pos` is a grapheme column of a line the rope holds (the end of a line included).
    fn on_text(&self, pos: TextPosition) -> bool {
        usize::try_from(pos.y).is_ok_and(|row| row < self.line_count()) && pos.x <= self.state.line_width(pos.y)
    }

    /// Runs `key` through the buffer and says what it did.
    ///
    /// Everything rat-text binds is consumed here: typing, backspace/delete, the word motions, home/end, the page
    /// keys, `ctrl+z` undo and `ctrl+shift+z` redo; a read-only area gets the motions only. `enter` in single-line
    /// mode is [`KeyOutcome::Ignored`] before the buffer sees it, so the caller can read it as submit.
    pub fn handle_key(&mut self, key: KeyEvent) -> KeyOutcome {
        if self.single_line && key.code == KeyCode::Enter {
            return KeyOutcome::Ignored;
        }
        self.clamp_cursor();
        self.clamp_scroll();
        let event = Event::Key(key);
        let outcome = if self.read_only {
            handle_readonly_events(&mut self.state, true, &event)
        } else {
            handle_events(&mut self.state, true, &event)
        };
        self.clamp_cursor();
        match outcome {
            TextOutcome::Continue => KeyOutcome::Ignored,
            TextOutcome::Unchanged => KeyOutcome::Used,
            // The cursor or the view moved: a frame is due, and the text is the same one.
            TextOutcome::Changed => KeyOutcome::Edited,
            TextOutcome::TextChanged => {
                self.changed();
                KeyOutcome::Edited
            }
        }
    }

    /// Inserts a pasted block at the cursor; `false` when a read-only area or an empty paste takes nothing.
    ///
    /// Line breaks stay line breaks in a multi-line area and become spaces in a single-line one, so a paste cannot
    /// smuggle a newline into a one-line field. Every line end becomes one `\n` first ([`line_ends`]).
    pub fn handle_paste(&mut self, text: &str) -> bool {
        if self.read_only || text.is_empty() {
            return false;
        }
        let text = line_ends(text);
        self.state.begin_undo_seq();
        let inserted = if self.single_line {
            self.state.insert_str(text.replace('\n', " "))
        } else {
            self.state.insert_str(text)
        };
        self.state.end_undo_seq();
        if inserted {
            self.changed();
        }
        inserted
    }

    /// Scrolls the text by `rows`, negative upwards, clamped to the text.
    pub fn scroll_by(&mut self, rows: i32) {
        let steps = rows.unsigned_abs() as usize;
        let top = if rows < 0 {
            self.scroll_top().saturating_sub(steps)
        } else {
            self.scroll_top().saturating_add(steps)
        };
        self.set_scroll_top(top);
    }

    /// The first line drawn at the top of the area, 0-based.
    pub fn scroll_top(&self) -> usize {
        self.state.offset().1 as usize
    }

    /// Scrolls so that `top` is the first line drawn, clamped to the last line.
    pub fn set_scroll_top(&mut self, top: usize) {
        let top = u32::try_from(top.min(self.line_count().saturating_sub(1))).unwrap_or(u32::MAX);
        self.state.set_offset((0, top));
        // A view that started inside a wrapped line starts the new top line at its start.
        self.state.set_sub_row_offset(0);
    }

    /// Where the cursor is on screen, given the rect the area was last rendered into.
    ///
    /// `None` before the first render, or when the cursor is scrolled out of `rect`; it is what the pane reports to
    /// the footer and what `$EDITOR`'s `+line` uses.
    pub fn cursor_screen(&self, rect: Rect) -> Option<Position> {
        let (x, y) = self.state.pos_to_screen(self.state.cursor())?;
        let pos = Position::new(x, y);
        rect.contains(pos).then_some(pos)
    }

    /// Draws the line-number gutter of `style`, then the text, its selection and its cursor, into `rect`. The rows
    /// drawn are coloured by the text's syntax ([`Area::set_language`]); the selection keeps its own style over them
    /// and the cursor keeps its own, so only foreground colours come from the syntax.
    pub fn render(&mut self, rect: Rect, buf: &mut Buffer, style: &AreaStyle) {
        let rect = rect.intersection(buf.area);
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let gutter = if style.line_numbers {
            gutter_width(self.text_lines()).min(rect.width)
        } else {
            0
        };
        let text_rect = Rect {
            x: rect.x + gutter,
            width: rect.width - gutter,
            ..rect
        };
        if text_rect.width == 0 {
            return;
        }
        self.clamp_cursor();
        self.clamp_scroll();
        let top = self.scroll_top();
        self.draw_text(text_rect, buf, style);
        // The widget scrolls to the cursor as it draws: the rows it brought in have no colours yet, so draw them again.
        if self.scroll_top() != top {
            self.draw_text(text_rect, buf, style);
        }
        show_held(text_rect, buf);
        // After the text: its layout of this frame says which screen row starts which line.
        if gutter > 0 {
            self.render_gutter(Rect { width: gutter, ..rect }, buf, style);
        }
    }

    /// The text of one frame, coloured for the rows that are at the top now.
    fn draw_text(&mut self, text_rect: Rect, buf: &mut Buffer, style: &AreaStyle) {
        self.paint(text_rect.height);
        // Long lines wrap at word boundaries to the pane's width: a line wider than the pane is never cut off, and a
        // narrower pane (a wider side panel) re-wraps it. `Shift` scrolled the text sideways instead, hiding the rest.
        TextArea::new()
            .style(style.text)
            .select_style(style.selection)
            .cursor_style(style.cursor)
            .text_wrap(TextWrap::Word(WRAP_MARGIN))
            .text_style(self.colours.iter().map(|c| Style::new().fg(style.shades.of(*c))))
            .render(text_rect, buf, &mut self.state);
    }

    /// Sets the state's text styles for the `height` rows from the top one, from the syntax: only those rows are
    /// queried and coloured, so a frame costs the page, not the file. Nothing is done when neither the text nor the
    /// window changed since the last call (the state keeps the styles).
    fn paint(&mut self, height: u16) {
        let top = self.scroll_top();
        let key = (self.generation, top, height);
        if self.painted == Some(key) {
            return;
        }
        self.painted = Some(key);
        self.colours.clear();
        if self.stale {
            self.stale = false;
            let text = self.state.text();
            self.syntax.set_text(&text);
        }
        let ranges = self.style_ranges(top, height);
        self.state.set_styles(ranges);
    }

    /// The byte ranges of the `height` rows from `top` that the syntax colours, as the state's styles: one range per
    /// coloured run, by index into [`Area::colours`].
    fn style_ranges(&mut self, top: usize, height: u16) -> Vec<(Range<usize>, usize)> {
        let last = top.saturating_add(usize::from(height)).min(self.line_count());
        let (Ok(top_line), Ok(last_line)) = (u32::try_from(top), u32::try_from(last)) else {
            return Vec::new();
        };
        let window = self
            .state
            .try_bytes_at_range(TextRange::new((0, top_line), (0, last_line)));
        let Ok(window) = window else {
            return Vec::new();
        };
        let Some(rows) = self.syntax.rows(window.start, window.end, last - top) else {
            return Vec::new();
        };
        let mut ranges = Vec::new();
        let mut at = window.start;
        for row in &rows {
            self.row_ranges(row, &mut at, &mut ranges);
            // The row was split off at a line break, which the text of the spans does not carry.
            at += 1;
        }
        ranges
    }

    /// The coloured runs of one row, appended to `ranges` and `at` moved past the row's text.
    fn row_ranges(&mut self, row: &[Span<'static>], at: &mut usize, ranges: &mut Vec<(Range<usize>, usize)>) {
        for span in row {
            if let Some(colour) = span.style.fg {
                let index = self.colour_index(colour);
                ranges.push((*at..*at + span.content.len(), index));
            }
            *at += span.content.len();
        }
    }

    /// The index of `colour` in the table the widget is given, added when it is not there yet.
    fn colour_index(&mut self, colour: Color) -> usize {
        if let Some(index) = self.colours.iter().position(|c| *c == colour) {
            return index;
        }
        self.colours.push(colour);
        self.colours.len() - 1
    }

    /// Draws each visible line's number on the first row it takes in the gutter `rect`; the rows a long line wraps onto
    /// stay blank. Reads the layout of the text's last render.
    fn render_gutter(&self, rect: Rect, buf: &mut Buffer, style: &AreaStyle) {
        let width = usize::from(rect.width).saturating_sub(1);
        for row in 0..rect.height {
            let Some(pos) = i16::try_from(row)
                .ok()
                .and_then(|r| self.state.relative_screen_to_pos((0, r)))
            else {
                break;
            };
            if pos.x != 0 || usize::try_from(pos.y).map_or(true, |line| line >= self.text_lines()) {
                continue;
            }
            let number = format!("{:>width$} ", pos.y + 1);
            buf.set_string(rect.x, rect.y + row, number, style.line_number_style);
        }
    }
}

impl Default for Area {
    /// An empty area, as [`Area::new`].
    fn default() -> Self {
        Self::new()
    }
}

/// Pasted `text` with every line end as one `\n`: a CRLF, a carriage return (what a terminal sends for a pasted line end) and
/// the others of [`HELD`].
fn line_ends(text: &str) -> String {
    text.replace("\r\n", "\n").replace(HELD.map(|(real, _)| real), "\n")
}

/// `text` as the buffer holds it: each character of [`HELD`] as its stand-in.
fn held(text: &str) -> Cow<'_, str> {
    if !text.contains(HELD.map(|(real, _)| real)) {
        return Cow::Borrowed(text);
    }
    let mut chars = text.chars().peekable();
    let mut out = String::with_capacity(text.len());
    while let Some(c) = chars.next() {
        let crlf = c == '\r' && chars.peek() == Some(&'\n');
        let stand_in = HELD.iter().find(|(real, _)| *real == c && !crlf);
        out.push(stand_in.map_or(c, |(_, stand_in)| *stand_in));
    }
    Cow::Owned(out)
}

/// The buffer's `text` with the real characters back: the reverse of [`held`].
fn given_back(text: String) -> String {
    if !text.contains(HELD.map(|(_, stand_in)| stand_in)) {
        return text;
    }
    text.chars()
        .map(|c| {
            HELD.iter()
                .find(|(_, stand_in)| *stand_in == c)
                .map_or(c, |(real, _)| *real)
        })
        .collect()
}

/// Draws [`HELD_MARK`] for each stand-in that `rect` shows.
fn show_held(rect: Rect, buf: &mut Buffer) {
    for pos in rect.positions() {
        let cell = &mut buf[pos];
        if cell.symbol().starts_with(HELD.map(|(_, stand_in)| stand_in)) {
            cell.set_symbol(HELD_MARK);
        }
    }
}

/// The number of graphemes in `text`: the unit rat-text's columns (and so its cursor) count.
fn graphemes(text: &str) -> usize {
    text.graphemes(true).count()
}

/// The width of the line-number gutter for `lines` lines: the digits of the last number and the space after it.
fn gutter_width(lines: usize) -> u16 {
    let digits = lines.max(1).ilog10() + 1;
    u16::try_from(digits)
        .unwrap_or(u16::MAX)
        .saturating_add(1)
        .max(MIN_GUTTER)
}

/// rat-text's word-wrap margin: a space in the last this-many columns breaks the line there (8 is its recommended value).
const WRAP_MARGIN: u16 = 8;

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyEventKind, KeyModifiers};

    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn row(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .filter_map(|x| buf.cell(Position::new(x, y)).map(|c| c.symbol().to_owned()))
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test]
    fn text_round_trips_and_the_trailing_newline_is_a_line() {
        let source = "fn main() {\n    println!(\"héllo\");\n}\n";
        let mut area = Area::with_text(source);
        assert_eq!(area.text(), source, "the text comes back byte for byte");
        assert_eq!(
            area.line_count(),
            4,
            "the rope counts the empty row after the last newline"
        );
        assert_eq!(area.text_lines(), 3, "the operator sees the three lines of the file");

        area.set_text("one\ntwo");
        assert_eq!(area.text(), "one\ntwo");
        assert_eq!(area.line_count(), 2);
        assert_eq!(area.text_lines(), 2, "no final newline, no row after it");
        assert_eq!(gutter_width(area.text_lines()), 2);
        assert_eq!(gutter_width(1234), 5, "four digits and the space after them");
    }

    #[test]
    fn text_lines_are_the_rows_the_operator_sees_with_or_without_a_trailing_newline() {
        let with = Area::with_text("one\ntwo\n");
        assert_eq!(with.line_count(), 3, "the rope adds the row the newline starts");
        assert_eq!(with.text_lines(), 2, "the file has two lines");

        let without = Area::with_text("one\ntwo");
        assert_eq!(without.line_count(), 2);
        assert_eq!(without.text_lines(), 2, "the same two lines without the newline");

        assert_eq!(Area::new().text_lines(), 1, "an empty area is one empty line");
        assert_eq!(Area::with_text("a\n\n").text_lines(), 2, "a blank last line is a line");
        assert_eq!(
            Area::with_text("a\n").text_lines(),
            1,
            "a file of one line and its newline"
        );
    }

    #[test]
    fn undo_and_redo_restore_the_text() {
        let mut area = Area::with_text("abc");
        assert_eq!(area.handle_key(key(KeyCode::Char('x'))), KeyOutcome::Edited);
        assert_eq!(area.text(), "xabc");

        assert!(area.undo(), "the typed character is undone");
        assert_eq!(area.text(), "abc");
        assert!(area.redo(), "and put back");
        assert_eq!(area.text(), "xabc");
    }

    #[test]
    fn a_read_only_area_keeps_the_text_but_moves_the_cursor() {
        let mut area = Area::with_text("abc");
        area.set_read_only(true);

        assert_eq!(area.handle_key(key(KeyCode::Char('x'))), KeyOutcome::Ignored);
        assert_eq!(area.text(), "abc", "typing is refused");
        assert!(!area.handle_paste("x"));

        assert_eq!(area.handle_key(key(KeyCode::Right)), KeyOutcome::Edited);
        assert_eq!(area.cursor_column(), 1, "the cursor still moves");
    }

    #[test]
    fn a_single_line_area_leaves_enter_to_the_caller() {
        let mut area = Area::new();
        area.set_single_line(true);

        assert_eq!(area.handle_key(key(KeyCode::Enter)), KeyOutcome::Ignored);
        assert_eq!(area.line_count(), 1);
        assert_eq!(area.handle_key(key(KeyCode::Char('n'))), KeyOutcome::Edited);
        assert_eq!(area.text(), "n");
    }

    #[test]
    fn a_paste_inserts_a_multi_line_block() {
        let mut area = Area::new();
        assert!(area.handle_paste("one\ntwo\nthree"));
        assert_eq!(area.text(), "one\ntwo\nthree");
        assert_eq!(area.line_count(), 3);
        assert_eq!(area.cursor_line(), 2);
        assert!(!area.handle_paste(""));

        let mut row = Area::new();
        row.set_single_line(true);
        assert!(row.handle_paste("a\nb"));
        assert_eq!(row.text(), "a b", "a one-line field takes no newline");
    }

    /// A file with a line end other than `\n` and CRLF (a log with a progress bar, a page break in old source) can be walked,
    /// drawn and edited, and keeps its bytes. rat-text panicked on a key or a draw past one.
    #[test]
    fn a_file_with_other_line_ends_can_be_walked_and_edited() {
        for end in ["\r", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}"] {
            let source = format!("{end}10 %{end}20 %\r\ndone\n");
            let mut area = Area::with_text(&source);
            assert_eq!(area.text(), source, "the text comes back byte for byte");
            assert_eq!(area.text_lines(), 2, "a line ends at a newline only, not at {end:?}");
            let rect = Rect::new(0, 0, 40, 3);
            let mut buf = Buffer::empty(rect);
            for code in [
                KeyCode::End,
                KeyCode::Down,
                KeyCode::Up,
                KeyCode::PageDown,
                KeyCode::PageUp,
            ] {
                area.handle_key(key(code));
                buf = Buffer::empty(rect);
                area.render(rect, &mut buf, &AreaStyle::default());
            }
            assert_eq!(row(&buf, 0), "1 ¶10 %¶20 %", "the frame marks {end:?}");
            area.set_cursor(0, 1);
            assert_eq!(area.handle_key(key(KeyCode::Char('x'))), KeyOutcome::Edited);
            assert_eq!(area.text(), format!("{end}x10 %{end}20 %\r\ndone\n"));
            assert!(
                area.select_span(0, end.len() + 1, end.len() + 3),
                "a match after it is found by its bytes"
            );
            assert_eq!(area.cursor_column(), 2);
        }
    }

    /// A long paste scrolls the view to its end; undone, the view is on the text again. rat-text kept the view past the end of
    /// the text and panicked on the next draw.
    #[test]
    fn undo_of_a_scrolled_paste_shows_the_text_again() {
        let mut area = Area::with_text("first\n");
        let rect = Rect::new(0, 0, 30, 6);
        let long = "a long line of words that wraps ".repeat(12);
        assert!(area.handle_paste(&format!("\n\n{long}\n{}", "more\n".repeat(40))));
        area.render(rect, &mut Buffer::empty(rect), &AreaStyle::default());
        assert!(area.scroll_top() > 2, "the view follows the paste");
        let undo = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert_eq!(area.handle_key(undo), KeyOutcome::Edited);
        assert_eq!(area.text(), "first\n");
        let mut buf = Buffer::empty(rect);
        area.render(rect, &mut buf, &AreaStyle::default());
        assert_eq!(row(&buf, 0), "1 first");
    }

    /// An edit of a line of a CRLF file sees the line without its line end and leaves the CRLF as it is.
    #[test]
    fn edit_line_keeps_a_crlf() {
        let mut area = Area::with_text("- [ ] one\r\n- [ ] two\r\n");
        assert!(area.edit_line(0, |line| Some(format!("{}!", line.replace("[ ]", "[x]")))));
        assert_eq!(area.text(), "- [x] one!\r\n- [ ] two\r\n");
    }

    /// Terminals send a pasted line end as a carriage return (Konsole, xterm, VTE). The rope ends a line there and rat-text
    /// does not count it, so its position arithmetic underflowed and the paste took the whole app down.
    #[test]
    fn a_paste_with_carriage_returns_is_its_lines() {
        for end in ["\r", "\r\n", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}"] {
            let mut area = Area::with_text("first\n");
            assert!(area.handle_paste(&format!("one{end}two{end}three")));
            assert_eq!(area.text(), "one\ntwo\nthreefirst\n", "a line end sent as {end:?}");
            assert_eq!((area.cursor_line(), area.cursor_column()), (2, 5));
            assert!(area.undo(), "the paste is one undo step");
            assert_eq!(area.text(), "first\n");

            let mut row = Area::new();
            row.set_single_line(true);
            assert!(row.handle_paste(&format!("a{end}b")));
            assert_eq!(row.text(), "a b", "a one-line field takes no line end {end:?}");
        }
    }

    #[test]
    fn goto_line_clamps_past_the_end() {
        let mut area = Area::with_text("one\ntwo");

        area.set_cursor(1, 2);
        assert_eq!(area.cursor_line(), 1);
        assert_eq!(area.cursor_column(), 2);

        area.goto_line(99);
        assert_eq!(area.cursor_line(), 1, "clamped to the last line");
        assert_eq!(area.cursor_column(), 0);
    }

    #[test]
    fn scrolling_is_clamped_to_the_text() {
        let mut area = Area::with_text("a\nb\nc");
        area.scroll_by(10);
        assert_eq!(area.scroll_top(), 2, "clamped to the last line");
        area.scroll_by(-10);
        assert_eq!(area.scroll_top(), 0, "and back to the first");
        area.set_scroll_top(1);
        assert_eq!(area.scroll_top(), 1);
    }

    #[test]
    fn render_puts_the_first_lines_in_the_buffer_with_the_cursor_reversed() {
        let mut area = Area::with_text("alpha\nbeta\ngamma");
        let rect = Rect::new(0, 0, 12, 3);
        let mut buf = Buffer::empty(rect);
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::default()
        };

        area.render(rect, &mut buf, &style);
        assert_eq!(row(&buf, 0), "alpha");
        assert_eq!(row(&buf, 1), "beta");
        assert_eq!(row(&buf, 2), "gamma");

        area.set_cursor(1, 1);
        area.render(rect, &mut buf, &style);
        let cursor = buf.cell(Position::new(1, 1)).map(|c| c.modifier);
        assert!(
            cursor.is_some_and(|m| m.contains(Modifier::REVERSED)),
            "the cursor cell is reverse video"
        );
        assert_eq!(area.cursor_screen(rect), Some(Position::new(1, 1)));
        assert_eq!(area.cursor_screen(Rect::new(0, 0, 1, 1)), None, "outside the rect");
    }

    #[test]
    fn render_draws_the_line_numbers_in_their_gutter() {
        let mut area = Area::with_text("alpha\nbeta");
        let rect = Rect::new(0, 0, 12, 2);
        let mut buf = Buffer::empty(rect);
        let style = AreaStyle::default();

        area.render(rect, &mut buf, &style);
        assert_eq!(row(&buf, 0), "1 alpha");
        assert_eq!(row(&buf, 1), "2 beta");
    }

    #[test]
    fn the_gutter_leaves_the_row_after_a_final_newline_unumbered() {
        // A file of one line and its newline: the rope holds a second, empty row, and it has no number.
        let mut area = Area::with_text("alpha\n");
        let rect = Rect::new(0, 0, 12, 2);
        let mut buf = Buffer::empty(rect);
        let style = AreaStyle::default();

        area.render(rect, &mut buf, &style);
        assert_eq!(row(&buf, 0), "1 alpha");
        assert_eq!(row(&buf, 1), "", "no number for the row that is not a line");

        // A file of two real lines and its newline numbers both, and nothing past them.
        let mut area = Area::with_text("alpha\nbeta\n");
        let mut buf = Buffer::empty(rect);
        area.render(rect, &mut buf, &style);
        assert_eq!(row(&buf, 0), "1 alpha");
        assert_eq!(row(&buf, 1), "2 beta");
    }

    #[test]
    fn an_unfocused_key_event_kind_is_not_a_typing_key() {
        let mut area = Area::new();
        let release = KeyEvent::new_with_kind(KeyCode::Char('a'), KeyModifiers::NONE, KeyEventKind::Release);
        assert_eq!(area.handle_key(release), KeyOutcome::Used);
        assert_eq!(area.text(), "");
    }

    /// A plain-styled area over `text` coloured as `lang`, drawn into a buffer `width` by `height`.
    fn drew(text: &str, lang: &str, width: u16, height: u16) -> (Area, Buffer) {
        let mut area = Area::with_text(text);
        area.set_language(Some(lang));
        let rect = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(rect);
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::default()
        };
        area.render(rect, &mut buf, &style);
        (area, buf)
    }

    #[test]
    fn the_syntax_colours_the_cells_and_the_cursor_keeps_its_own_style() {
        let (mut area, buf) = drew("fn main() {}\nlet x = 1;\n", "rs", 20, 4);
        let text_fg = AreaStyle::default().text.fg.expect("the text style has a colour");
        // Cells without a colour of their own carry `Color::Reset` here, and the cursor sits on the first one until
        // it is moved.
        assert!(
            buf[(0, 0)].modifier.contains(Modifier::REVERSED),
            "the cursor is on `f`"
        );
        let keyword = buf[(1, 0)].fg;
        assert_ne!(keyword, Color::Reset, "`fn` is coloured");
        assert_ne!(keyword, text_fg, "the keyword is not the plain text colour");
        assert_eq!(buf[(2, 0)].fg, text_fg, "punctuation keeps the text colour");
        assert_eq!(
            buf[(0, 0)].fg,
            Color::Reset,
            "the cursor takes no colour from the syntax"
        );

        // The cursor cell is the reversed cell of the buffer and takes no colour from the syntax.
        area.set_cursor(1, 0);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 4));
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::default()
        };
        area.render(Rect::new(0, 0, 20, 4), &mut buf, &style);
        assert!(
            buf[(0, 1)].modifier.contains(Modifier::REVERSED),
            "the cursor is its own style, not the syntax's"
        );
        assert_eq!(buf[(0, 1)].fg, Color::Reset, "the cursor takes no colour");
    }

    #[test]
    fn a_selection_keeps_its_background_over_the_syntax_colours() {
        let (mut area, _) = drew("fn main() {}\n", "rs", 20, 2);
        area.state.set_selection((0, 0), (2, 0));
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 2));
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::default()
        };
        area.render(Rect::new(0, 0, 20, 2), &mut buf, &style);
        assert_eq!(
            buf[(1, 0)].bg,
            style.selection.bg.expect("the selection style has a background"),
            "the selected cell keeps the selection's background"
        );
        // rat-text patches the selection on top of the base style, so inside a selection the foreground is the text
        // style's: the background is what the syntax never touches.
        assert_eq!(buf[(1, 0)].fg, style.text.fg.expect("a text colour"));
    }

    #[test]
    fn a_replaced_line_is_one_undo_step() {
        let mut area = Area::with_text("- [ ] a\n");
        assert!(area.edit_line(0, |_| Some("- [x] a".to_owned())));
        assert!(area.undo());
        assert_eq!(area.text(), "- [ ] a\n", "one undo gives the line back");
    }

    #[test]
    fn a_replaced_line_keeps_its_crlf_end() {
        let mut area = Area::with_text("- [ ] a\r\nb\r\n");
        assert!(area.edit_line(0, |line| Some(line.replace("[ ]", "[x]"))));
        assert_eq!(area.text(), "- [x] a\r\nb\r\n");
    }

    /// A paste over a selection is one step too: one undo gives the selected text back.
    #[test]
    fn a_paste_over_a_selection_is_one_undo_step() {
        let mut area = Area::with_text("old\n");
        assert!(area.select_span(0, 0, 3));
        assert!(area.handle_paste("new"));
        assert_eq!(area.text(), "new\n");
        assert!(area.undo());
        assert_eq!(area.text(), "old\n");
    }

    #[test]
    fn a_scroll_to_a_line_shows_it_from_its_start() {
        let long = "word ".repeat(30);
        let mut area = Area::with_text(&format!("start {long}\n{long}end\n"));
        area.set_cursor(0, 150);
        let rect = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(rect);
        area.render(rect, &mut buf, &AreaStyle::default());
        area.set_scroll_top(0);
        let mut buf = Buffer::empty(rect);
        area.render(rect, &mut buf, &AreaStyle::default());
        assert!(row(&buf, 0).contains("start"), "{:?}", row(&buf, 0));
    }

    /// A jump brings rows into view as they are drawn: they have their colours in that frame.
    #[test]
    fn rows_a_cursor_move_brings_into_view_are_coloured_at_once() {
        let (mut area, first) = drew(&"fn main() {}\n".repeat(300), "rs", 40, 6);
        let keyword = first[(1, 0)].fg;
        area.goto_line(200);
        let rect = Rect::new(0, 0, 40, 6);
        let mut buf = Buffer::empty(rect);
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::default()
        };
        area.render(rect, &mut buf, &style);
        for y in 0..6 {
            assert_eq!(buf[(1, y)].fg, keyword, "row {y}: {:?}", row(&buf, y));
        }
    }

    /// Moving the cursor changes no text, so the text is not taken again; every edit is.
    #[test]
    fn a_cursor_move_parses_nothing_and_every_edit_does() {
        let (mut area, _) = drew("fn main() {}\nlet x = 1;\n", "rs", 20, 4);
        let rect = Rect::new(0, 0, 20, 4);
        let frame = |area: &mut Area| {
            area.render(rect, &mut Buffer::empty(rect), &AreaStyle::default());
            area.parses()
        };
        let before = frame(&mut area);
        for code in [KeyCode::Right, KeyCode::Down, KeyCode::End, KeyCode::Home] {
            area.handle_key(key(code));
        }
        assert_eq!(frame(&mut area), before, "moves");
        let mut parses = before;
        for code in [
            KeyCode::Char('x'),
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Enter,
            KeyCode::Tab,
        ] {
            area.handle_key(key(code));
            let now = frame(&mut area);
            assert_eq!(now, parses + 1, "{code:?}");
            parses = now;
        }
        area.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
        assert_eq!(frame(&mut area), parses + 1, "undo");
    }

    #[test]
    fn a_frame_colours_only_the_rows_it_draws() {
        // 500 lines, 8 rows: the styles of the state stay inside the drawn rows' bytes, and a later frame with nothing
        // changed parses nothing at all.
        let text = "fn main() {}\n".repeat(500);
        let (area, _) = drew(&text, "rs", 40, 8);
        let styles: Vec<_> = area.state.styles().expect("styles were set").collect();
        assert!(!styles.is_empty(), "the drawn rows are coloured");
        let page_end = 8 * "fn main() {}\n".len();
        assert!(
            styles.iter().all(|(range, _)| range.end <= page_end),
            "no style past the page: {:?}",
            styles.iter().map(|(r, _)| r.end).max()
        );
        assert_eq!(area.parses(), 1, "one parse for the whole file, none per frame");
    }

    #[test]
    fn a_scrolled_window_is_coloured_for_the_rows_it_shows() {
        let text = "fn main() {}\n".repeat(300);
        let mut area = Area::with_text(&text);
        area.set_language(Some("rs"));
        let rect = Rect::new(0, 0, 40, 6);
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::default()
        };
        let mut buf = Buffer::empty(rect);
        area.render(rect, &mut buf, &style);
        let top: Vec<(Range<usize>, usize)> = area.state.styles().expect("styles").collect();

        area.set_scroll_top(200);
        let mut buf = Buffer::empty(rect);
        area.render(rect, &mut buf, &style);
        let scrolled: Vec<(Range<usize>, usize)> = area.state.styles().expect("styles").collect();
        assert!(!scrolled.is_empty(), "the rows drawn after a scroll are coloured");
        let window = 200 * "fn main() {}\n".len();
        assert!(scrolled.iter().all(|(range, _)| range.start >= window), "{scrolled:?}");
        assert_ne!(top, scrolled, "the styles follow the scroll, not the old rows");
    }

    #[test]
    fn a_change_reparses_once_and_an_unknown_extension_is_plain() {
        let mut area = Area::with_text("fn main() {}\n");
        area.set_language(Some("rs"));
        assert_eq!(area.parses(), 1, "the text is parsed once when the language is set");
        assert_eq!(area.handle_key(key(KeyCode::Char('/'))), KeyOutcome::Edited);
        let rect = Rect::new(0, 0, 20, 2);
        let mut buf = Buffer::empty(rect);
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::default()
        };
        area.render(rect, &mut buf, &style);
        assert_eq!(area.parses(), 2, "the next frame reparses the text once");
        area.render(rect, &mut buf, &style);
        assert_eq!(area.parses(), 2, "a frame with nothing changed parses nothing");
        assert!(area.plain_note().is_none(), "a small rust file is coloured");

        let mut plain = Area::with_text("fn main() {}\n");
        plain.set_language(Some("txt"));
        assert_eq!(plain.parses(), 0, "no grammar, no parse");
        assert!(plain.plain_note().is_none(), "an unknown extension says nothing");
    }

    #[test]
    fn the_generation_moves_with_the_text_and_not_with_a_frame() {
        let mut area = Area::with_text("abc");
        let before = area.generation();
        let rect = Rect::new(0, 0, 12, 2);
        area.render(rect, &mut Buffer::empty(rect), &AreaStyle::default());
        assert_eq!(area.generation(), before, "a frame changes no text");
        assert_eq!(area.handle_key(key(KeyCode::Char('x'))), KeyOutcome::Edited);
        let typed = area.generation();
        assert_ne!(typed, before, "a typed character is a new text");
        area.set_text("other");
        assert_ne!(area.generation(), typed, "and so is a replaced one");
    }

    #[test]
    fn select_span_marks_the_match_of_a_search_in_graphemes() {
        // `wörld` is bytes 5..11 of its line and the columns 4 to 8.
        let mut area = Area::with_text("one\nthé wörld wide");
        assert!(area.select_span(1, 5, 11), "the line is there");
        assert_eq!(
            (area.cursor_line(), area.cursor_column()),
            (1, 4),
            "the cursor is at its start"
        );

        let rect = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(rect);
        let style = AreaStyle {
            line_numbers: false,
            ..AreaStyle::default()
        };
        area.render(rect, &mut buf, &style);
        let selected = style.selection.bg.expect("the selection style has a background");
        let marked: String = (0..20_u16)
            .filter(|x| buf[(*x, 1)].bg == selected)
            .map(|x| buf[(x, 1)].symbol())
            .collect();
        assert_eq!(marked, "wörld");

        assert!(!area.select_span(9, 0, 1), "there is no line 9");
        assert_eq!((area.cursor_line(), area.cursor_column()), (1, 4), "nothing moved");
    }

    #[test]
    fn the_tab_key_indents_by_the_tab_width() {
        for (width, indent) in [(2, "  "), (0, " ")] {
            let mut area = Area::new();
            area.set_tab_width(width);
            assert_eq!(area.handle_key(key(KeyCode::Tab)), KeyOutcome::Edited);
            assert_eq!(area.text(), indent, "a tab width of {width}");
        }
    }

    #[test]
    fn selecting_past_the_end_of_the_text_keeps_the_cursor_on_it() {
        let mut area = Area::with_text("ab");
        area.set_cursor(0, 2);
        area.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!((area.cursor_line(), area.cursor_column()), (0, 2));
        area.handle_key(key(KeyCode::Char('x')));
        assert_eq!(area.text(), "abx", "typing goes on at the end");
    }

    #[test]
    fn a_pane_with_no_rows_neither_scrolls_nor_parses() {
        let mut area = Area::with_text(&"fn main() {}\n".repeat(10));
        area.set_language(Some("rs"));
        area.set_cursor(5, 0);
        area.handle_key(key(KeyCode::Char('x')));
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 4));
        area.render(Rect::new(0, 0, 20, 0), &mut buf, &AreaStyle::default());
        assert_eq!(area.scroll_top(), 0, "the first line is still the top one");
        assert_eq!(area.parses(), 1, "the changed text waits for a frame that shows it");
    }

    #[test]
    fn a_long_line_wraps_inside_the_pane_and_not_over_its_neighbour() {
        let mut area = Area::with_text("abcdefghijklmnopqrstuvwxyz");
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 5));
        area.render(Rect::new(0, 0, 12, 5), &mut buf, &AreaStyle::default());
        let cells = |from: u16, to: u16| -> String {
            (0..5_u16)
                .flat_map(|y| (from..to).map(move |x| (x, y)))
                .map(|at| buf[at].symbol())
                .collect()
        };
        assert_eq!(cells(0, 2).trim_end(), "1", "one line, one number");
        assert_eq!(cells(2, 12).replace(' ', ""), "abcdefghijklmnopqrstuvwxyz");
        assert_eq!(
            cells(12, 20).trim(),
            "",
            "the columns right of the pane are not its own"
        );
    }

    #[test]
    fn a_keyword_has_the_same_colour_on_every_row() {
        let (_, buf) = drew("fn a() {}\nfn b() {}\nfn c() {}\n", "rs", 20, 4);
        // The cursor covers the `f` of the first row, so the `n` stands for it.
        let keyword = buf[(1, 0)].fg;
        assert_ne!(keyword, buf[(2, 0)].fg, "`fn` is coloured, the space after it is not");
        for y in [1_u16, 2] {
            assert_eq!((buf[(0, y)].fg, buf[(1, y)].fg), (keyword, keyword), "row {y}");
            assert_eq!(buf[(2, y)].fg, buf[(2, 0)].fg, "row {y}: the space");
        }
    }
}

#[cfg(test)]
mod hostile {
    use crossterm::event::KeyModifiers;
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};

    use super::*;

    /// One thing a user does to the buffer.
    #[derive(Debug, Clone)]
    enum Step {
        Key(KeyCode, KeyModifiers),
        Paste(String),
        Undo,
        Redo,
    }

    /// Text with the characters the rope counts as line ends and a paste can carry.
    fn text_with_breaks() -> impl Strategy<Value = String> {
        let breaks = ["\r", "\r\n", "\n", "\u{b}", "\u{c}", "\u{85}", "\u{2028}", "\u{2029}"];
        let piece = prop_oneof![
            2 => hostile_text(),
            1 => proptest::sample::select(breaks.to_vec()).prop_map(str::to_owned),
        ];
        prop::collection::vec(piece, 0..6).prop_map(|parts| parts.concat())
    }

    fn step() -> impl Strategy<Value = Step> {
        let keys = [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Enter,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Char('a'),
            KeyCode::Char('d'),
            KeyCode::Char('x'),
            KeyCode::Char('y'),
            KeyCode::Char('\u{301}'),
        ];
        let mods = [
            KeyModifiers::NONE,
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SHIFT,
            KeyModifiers::CONTROL.union(KeyModifiers::SHIFT),
        ];
        prop_oneof![
            6 => (proptest::sample::select(keys.to_vec()), proptest::sample::select(mods.to_vec()))
                .prop_map(|(code, m)| Step::Key(code, m)),
            2 => text_with_breaks().prop_map(Step::Paste),
            1 => Just(Step::Undo),
            1 => Just(Step::Redo),
        ]
    }

    proptest! {
        #![proptest_config(cases())]

        /// Any run of keys, pastes and undo steps over any file, drawn after each one: nothing panics, and the cursor is
        /// on a line and a column the text has.
        #[test]
        fn keys_and_pastes_over_any_text_keep_the_cursor_on_it(
            initial in text_with_breaks(),
            single_line in any::<bool>(),
            steps in prop::collection::vec(step(), 0..30),
        ) {
            let mut area = Area::with_text(&initial);
            prop_assert_eq!(&area.text(), &initial, "the text comes back byte for byte");
            area.set_single_line(single_line);
            let rect = Rect::new(0, 0, 24, 6);
            for s in steps {
                match s {
                    Step::Key(code, m) => {
                        area.handle_key(KeyEvent::new(code, m));
                    }
                    Step::Paste(text) => {
                        area.handle_paste(&text);
                    }
                    Step::Undo => {
                        area.undo();
                    }
                    Step::Redo => {
                        area.redo();
                    }
                }
                area.render(rect, &mut Buffer::empty(rect), &AreaStyle::default());
                prop_assert!(area.on_text(area.state.cursor()), "the cursor {:?} is off the text", area.state.cursor());
            }
        }
    }
}
