//! Multi-line prompt editor with input history, after Pi's editor.
//!
//! Text is a list of logical lines with a grapheme-aware cursor; rows soft-wrap at the render width (wide CJK and
//! emoji count two cells) and each line caches its wrap until it changes. Enter submits (read with
//! [`Editor::take_submit`]); Shift/Alt+Enter, Ctrl+J and a trailing backslash insert a newline. Up/Down move over
//! visual rows and browse the [`History`] from the first row (Down past the newest entry restores the draft).
//! Emacs kill/yank, word motions and an undo stack (typing coalesced per word) follow Pi. Large pastes collapse into
//! a `[paste #1 +42 lines]` marker that is expanded on submit. A clipboard image is an `[image #1]` marker that expands to
//! its file's path on submit (see [`Editor::insert_image`]).
//!
//! With an [`EditorFrame`] set (and at least [`frame::MIN_WIDTH`] columns) the borders carry status items,
//! `╭─ model › main ───╮`, and text rows draw as `│  text … │`, aligned with the item text; the `↑ N more`
//! scroll hints are not drawn then.
//!
//! [`Area`] is the other editor of this module: a ropey-backed buffer (rat-text, behind its own facade) that the
//! edit pane, the notes input row and the commit box edit through. The prompt editor above is separate from it.
//!
//! [`select`](self) holds the mouse selection over the prompt: a screen cell to a (line, char) point and back, and the
//! text of a point range (see [`Editor::pos_at`], [`Editor::text_between`]). A selection only reads: nothing it does
//! edits the buffer.

mod area;
mod draft;
mod frame;
mod history;
mod keys;
mod select;
mod text;

use std::ops::Range;

use crate::text::slice_or_empty;
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Modifier, Style};

pub use area::{Area, AreaStyle, KeyOutcome};
pub use draft::EditorDraft;
pub use frame::{
    Chrome, Edge, EditorFrame, FrameItem, FrameSegment, FrameUpdate, MAX_CHARS, MAX_ITEMS, MAX_SEGMENTS, MIN_WIDTH,
    Run, border_line, fit_items, parse_editor_frame,
};
pub use history::History;
pub(crate) use keys::clean_paste;
use text::{Pos, Row};

use crate::component::{Component, Handled};
use crate::theme::{Theme, Token};

/// Undo steps kept.
const UNDO_MAX: usize = 100;
/// A paste with at least this many lines collapses into a marker (paste-file's `minLines`; the app sets it).
const PASTE_MIN_LINES: usize = 25;
/// A paste with fewer lines but more characters than this (one huge line) collapses too.
const PASTE_MAX_CHARS: usize = 20_000;

/// A logical line and its wrap at the editor's current wrap width (`None` until needed).
#[derive(Debug, Clone, Default)]
struct Line {
    text: String,
    wrap: Option<Vec<(usize, usize)>>,
}

impl Line {
    fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            wrap: None,
        }
    }
}

/// A collapsed paste: the marker in the text and the text it stands for.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Paste {
    marker: String,
    text: String,
}

/// Editor state for undo and the history draft. The pastes are not in it: a marker's number is used once per prompt, so
/// the text alone says which paste it means (and a step does not copy a big paste).
#[derive(Debug, Clone)]
struct Snapshot {
    lines: Vec<String>,
    cursor: Pos,
}

/// What the previous key did, for undo coalescing and kill accumulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Last {
    Other,
    Typed,
    Killed,
}

/// The prompt editor. See the [module docs](self).
#[derive(Debug)]
pub struct Editor {
    lines: Vec<Line>,
    cursor: Pos,
    /// Wrap width the line caches hold (render width minus one spare column for the cursor).
    wrap_width: usize,
    /// All visual rows, rebuilt from the line caches after an edit.
    rows: Option<Vec<Row>>,
    scroll: usize,
    max_rows: u16,
    border: Token,
    /// Display column kept over Up/Down moves.
    preferred: Option<usize>,
    last: Last,
    undo: Vec<Snapshot>,
    killed: String,
    /// The collapsed pastes and images since the last submit. One stays when its marker leaves the text: an undo or a yank
    /// can bring the marker back.
    pastes: Vec<Paste>,
    paste_count: usize,
    image_count: usize,
    /// The cleaned text of every paste since the last submit, in paste order (for paste-file).
    live_pastes: Vec<String>,
    /// The pastes of the prompt submitted with Enter, until taken.
    submitted_pastes: Vec<String>,
    /// The pastes kept inline by choice (see [`Editor::forget_paste`]), and those of the submitted prompt.
    kept_inline: Vec<String>,
    submitted_inline: Vec<String>,
    /// Pastes of at least this many lines collapse into a marker.
    collapse_lines: usize,
    history: History,
    /// Index into the history while browsing (0 = newest) and the draft to restore.
    browsing: Option<(usize, Snapshot)>,
    submitted: Option<String>,
    /// The submitted prompt is a command of the user's own (see [`Editor::is_shell_line`]).
    submitted_shell: bool,
    /// The text is only ever text (see [`Editor::set_takes_shell`]).
    text_only: bool,
    /// Cursor offset inside the last render area.
    cursor_at: Option<(u16, u16)>,
    frame: Option<EditorFrame>,
    /// Row offset of the bottom border in the last render, when it was framed.
    framed_bottom: Option<u16>,
    /// The byte range of the command the prompt runs, drawn in the accent colour (see [`Editor::set_command_mark`]).
    command_mark: Option<Range<usize>>,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

impl Editor {
    /// An empty editor with no history, at most 10 visible text rows.
    pub fn new() -> Self {
        Self {
            lines: vec![Line::default()],
            cursor: Pos::default(),
            wrap_width: 79,
            rows: None,
            scroll: 0,
            max_rows: 10,
            border: Token::Border,
            preferred: None,
            last: Last::Other,
            undo: Vec::new(),
            killed: String::new(),
            pastes: Vec::new(),
            paste_count: 0,
            image_count: 0,
            live_pastes: Vec::new(),
            submitted_pastes: Vec::new(),
            kept_inline: Vec::new(),
            submitted_inline: Vec::new(),
            collapse_lines: PASTE_MIN_LINES,
            history: History::default(),
            browsing: None,
            submitted: None,
            submitted_shell: false,
            text_only: false,
            cursor_at: None,
            frame: None,
            framed_bottom: None,
            command_mark: None,
        }
    }

    /// Sets or removes the status items drawn on the borders.
    pub fn set_frame(&mut self, frame: Option<EditorFrame>) {
        self.frame = frame;
    }

    /// The frame set with [`Editor::set_frame`].
    pub fn frame(&self) -> Option<&EditorFrame> {
        self.frame.as_ref()
    }

    /// True when the frame asks the app to hide its footer.
    pub fn hides_footer(&self) -> bool {
        self.frame.as_ref().is_some_and(|f| f.hide_footer)
    }

    /// True when `pos` is on the hint of the top border, for an editor last rendered framed into `area`.
    pub fn frame_hint_at(&self, area: Rect, pos: Position) -> bool {
        self.framed_bottom.is_some()
            && area.contains(pos)
            && pos.y == area.y
            && self
                .frame
                .as_ref()
                .is_some_and(|f| f.hint_at(area.width, pos.x - area.x))
    }

    /// The `id` of the frame item at `pos`, for an editor last rendered framed into `area`.
    pub fn frame_item_at(&self, area: Rect, pos: Position) -> Option<String> {
        let bottom = self.framed_bottom?;
        if !area.contains(pos) {
            return None;
        }
        let edge = match pos.y - area.y {
            0 => Edge::Top,
            y if y == bottom => Edge::Bottom,
            _ => return None,
        };
        self.frame
            .as_ref()?
            .item_at(edge, area.width, pos.x - area.x)?
            .id
            .clone()
    }

    /// Text columns at render width `width`: offset and width (framed: `│  ` before and ` │` after).
    fn text_cols(&self, width: u16) -> (u16, u16) {
        if self.frame.is_some() && width >= MIN_WIDTH {
            (3, width - 5)
        } else {
            (0, width)
        }
    }

    /// The text as shown (paste markers not expanded).
    pub fn text(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// True when the editor holds no text.
    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].text.is_empty()
    }

    /// The cursor as a byte offset into [`Editor::text`].
    pub fn cursor_offset(&self) -> usize {
        let before: usize = self.lines[..self.cursor.line].iter().map(|l| l.text.len() + 1).sum();
        before + self.cursor.col
    }

    /// Replaces the bytes `range` of [`Editor::text`] with `with` as one undo step; the cursor ends after `with`.
    pub fn replace_range(&mut self, range: Range<usize>, with: &str) {
        self.push_undo();
        let (from, to) = (self.offset_pos(range.start), self.offset_pos(range.end));
        self.edit(from, to, with);
    }

    /// Draws the bytes `range` of [`Editor::text`] in the accent colour, or nothing for `None`: the command the prompt
    /// runs. A range that spans lines is not drawn.
    pub fn set_command_mark(&mut self, range: Option<Range<usize>>) {
        self.command_mark = range;
    }

    /// The position of the byte `offset` of [`Editor::text`], clamped to the end of the text.
    fn offset_pos(&self, offset: usize) -> Pos {
        let mut left = offset;
        for (line, l) in self.lines.iter().enumerate() {
            if left <= l.text.len() {
                return Pos { line, col: left };
            }
            left -= l.text.len() + 1;
        }
        let line = self.lines.len() - 1;
        Pos {
            line,
            col: self.lines[line].text.len(),
        }
    }

    /// Replaces the text (cursor at the end) as one undo step. Control characters are dropped (see `without_controls`).
    pub fn set_text(&mut self, text: &str) {
        self.push_undo();
        self.browsing = None;
        self.load_text(text, false);
    }

    /// True while the text is a history entry Up or Down brought back, not edited since.
    pub fn is_browsing(&self) -> bool {
        self.browsing.is_some()
    }

    /// The prompt submitted with Enter since the last call: paste markers expanded, trimmed, never empty.
    pub fn take_submit(&mut self) -> Option<String> {
        self.submitted.take()
    }

    /// Whether the prompt is a command the user runs themselves (`!command`): its first character is a `!` that was typed, or
    /// that a paste of one line brought. A paste of several lines that starts with one is a text (a log, a Markdown picture),
    /// and Enter must not run it. The frame's colour and what Enter does both read this.
    pub fn is_shell_line(&self) -> bool {
        let text = self.lines[0].text.trim_start();
        if self.text_only || !text.starts_with('!') {
            return false;
        }
        // Most prompts hold no multi-line paste: no copy of the text is needed to see it.
        if !self
            .live_pastes
            .iter()
            .chain(&self.kept_inline)
            .any(|paste| paste.trim().contains('\n'))
        {
            return true;
        }
        let text = self.text();
        let text = text.trim_start();
        let begins = |paste: &String| paste.trim().contains('\n') && text.starts_with(paste.trim());
        !self.live_pastes.iter().chain(&self.kept_inline).any(begins)
    }

    /// Whether the prompt submitted with Enter was a command of the user's own (see [`Editor::is_shell_line`]). Taken once.
    pub fn take_submitted_shell(&mut self) -> bool {
        std::mem::take(&mut self.submitted_shell)
    }

    /// `false`: a `!` in front has no meaning (a plan's feedback box).
    pub fn set_takes_shell(&mut self, takes: bool) {
        self.text_only = !takes;
    }

    /// Pastes of at least `lines` lines collapse into a marker; shorter ones are inserted as text.
    pub fn set_collapse_lines(&mut self, lines: usize) {
        self.collapse_lines = lines.max(1);
    }

    /// Inserts `text` at the cursor as typed text (one undo step): not a paste, so no marker and nothing for paste-file.
    pub fn insert_text(&mut self, text: &str) {
        self.push_undo();
        self.edit(self.cursor, self.cursor, &without_controls(text));
    }

    /// Forgets `text` as a paste for paste-file: it stays in the prompt and is not offered again on submit.
    pub fn forget_paste(&mut self, text: &str) {
        // The record holds the paste as it was inserted: line ends and tabs rewritten.
        let text = clean_paste(text);
        if let Some(at) = self.live_pastes.iter().position(|p| *p == text) {
            let kept = self.live_pastes.remove(at);
            self.kept_inline.push(kept);
        }
    }

    /// Inserts a clipboard image's file as an `[image #N]` marker at the cursor (Node's clipboard image): the marker shows
    /// in the prompt, and on submit it expands to `path`, which the message sends as an image. Deleting the marker drops
    /// the image. `note` (a scaled image's label) follows the number: `[image #N: note]`.
    pub fn insert_image(&mut self, path: &str, note: Option<&str>) {
        self.image_count += 1;
        let marker = match note {
            Some(note) => format!("[image #{}: {note}]", self.image_count),
            None => format!("[image #{}]", self.image_count),
        };
        self.push_undo();
        self.pastes.push(Paste {
            marker: marker.clone(),
            text: path.to_owned(),
        });
        self.edit(self.cursor, self.cursor, &marker);
    }

    /// The pasted texts of the prompt submitted with Enter, in paste order, in the editor's inserted form (line ends
    /// as `\n`, tabs as four spaces, control characters dropped). Taken once: a second call returns empty.
    pub fn take_submitted_pastes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.submitted_pastes)
    }

    /// Border color (Pi colors it by thinking level). Text starting with `!` uses [`Token::BashMode`] instead.
    pub fn set_border_token(&mut self, token: Token) {
        self.border = token;
    }

    /// Most text rows shown before the editor scrolls (Pi: 30% of the terminal, at least 5).
    pub fn set_max_rows(&mut self, rows: u16) {
        self.max_rows = rows.max(1);
    }

    /// The prompt history (to save it).
    pub fn history(&self) -> &History {
        &self.history
    }

    /// The prompt history (to load it or add entries).
    pub fn history_mut(&mut self) -> &mut History {
        &mut self.history
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            lines: self.lines.iter().map(|l| l.text.clone()).collect(),
            cursor: self.cursor,
        }
    }

    fn restore(&mut self, s: &Snapshot) {
        self.lines = s.lines.iter().map(|l| Line::new(l)).collect();
        self.cursor = s.cursor;
        self.rows = None;
    }

    /// Saves an undo step; the next typed character starts a new one.
    fn push_undo(&mut self) {
        self.last = Last::Other;
        if self.undo.len() == UNDO_MAX {
            self.undo.remove(0);
        }
        self.undo.push(self.snapshot());
    }

    /// Replaces the whole text without touching history browsing; cursor at the start or end.
    fn load_text(&mut self, text: &str, at_start: bool) {
        self.lines = without_controls(text).split('\n').map(Line::new).collect();
        self.cursor = if at_start {
            Pos::default()
        } else {
            let line = self.lines.len() - 1;
            Pos {
                line,
                col: self.lines[line].text.len(),
            }
        };
        self.scroll = 0;
        self.rows = None;
    }

    /// Replaces the text between `from` and `to` (`from <= to`) with `text`, puts the cursor after it and returns
    /// the removed text. The one primitive every edit goes through; it ends history browsing.
    fn edit(&mut self, from: Pos, to: Pos, text: &str) -> String {
        self.browsing = None;
        let head = slice_or_empty(&self.lines[from.line].text, ..from.col);
        let tail = slice_or_empty(&self.lines[to.line].text, to.col..);
        let mut removed: Vec<&str> = self.lines[from.line..=to.line]
            .iter()
            .map(|l| l.text.as_str())
            .collect();
        if let Some(last) = removed.last_mut() {
            *last = slice_or_empty(last, ..to.col);
        }
        removed[0] = removed[0].get(from.col.min(removed[0].len())..).unwrap_or_default();
        let removed = removed.join("\n");
        let joined = format!("{head}{text}{tail}");
        let tail_len = tail.len();
        let new: Vec<Line> = joined.split('\n').map(Line::new).collect();
        let line = from.line + new.len() - 1;
        let col = new[new.len() - 1].text.len() - tail_len;
        self.lines.splice(from.line..=to.line, new);
        self.cursor = Pos { line, col };
        self.rows = None;
        removed
    }

    fn line(&self) -> &str {
        &self.lines[self.cursor.line].text
    }

    /// The position one grapheme before `p`, across line ends; a marker is one grapheme.
    fn before(&self, p: Pos) -> Pos {
        match p {
            Pos { line: 0, col: 0 } => p,
            Pos { line, col: 0 } => Pos {
                line: line - 1,
                col: self.lines[line - 1].text.len(),
            },
            Pos { line, col } => {
                let s = &self.lines[line].text;
                let col = match self.marker_ending(slice_or_empty(s, ..col)) {
                    Some(marker) => col - marker.len(),
                    None => text::prev_grapheme(s, col),
                };
                Pos { line, col }
            }
        }
    }

    /// The position one grapheme after `p`, across line ends; a marker is one grapheme.
    fn after(&self, p: Pos) -> Pos {
        let s = &self.lines[p.line].text;
        if p.col < s.len() {
            let col = match self.marker_starting(slice_or_empty(s, p.col..)) {
                Some(marker) => p.col + marker.len(),
                None => text::next_grapheme(s, p.col),
            };
            Pos { line: p.line, col }
        } else if p.line + 1 < self.lines.len() {
            Pos {
                line: p.line + 1,
                col: 0,
            }
        } else {
            p
        }
    }

    /// The start of the word before `p`; a marker is one word.
    fn word_before(&self, p: Pos) -> Pos {
        if p.col == 0 {
            return self.before(p);
        }
        let s = &self.lines[p.line].text;
        let word_end = slice_or_empty(s, ..p.col).trim_end();
        let col = match self.marker_ending(word_end) {
            Some(marker) => word_end.len() - marker.len(),
            None => text::word_left(s, p.col),
        };
        Pos { line: p.line, col }
    }

    /// The marker of a paste or an image that `text` ends with.
    fn marker_ending(&self, text: &str) -> Option<&str> {
        self.pastes
            .iter()
            .map(|p| p.marker.as_str())
            .find(|m| text.ends_with(m))
    }

    /// The marker of a paste or an image that `text` starts with.
    fn marker_starting(&self, text: &str) -> Option<&str> {
        self.pastes
            .iter()
            .map(|p| p.marker.as_str())
            .find(|m| text.starts_with(m))
    }

    /// The end of the word after `p`; a marker is one word.
    fn word_after(&self, p: Pos) -> Pos {
        let s = &self.lines[p.line].text;
        if p.col == s.len() {
            return self.after(p);
        }
        let word = slice_or_empty(s, p.col..).trim_start();
        let col = match self.marker_starting(word) {
            Some(marker) => s.len() - word.len() + marker.len(),
            None => text::word_right(s, p.col),
        };
        Pos { line: p.line, col }
    }

    /// Sets the wrap width for a render width; drops the wrap caches when it changes.
    fn set_width(&mut self, width: u16) {
        let wrap = usize::from(width.saturating_sub(1)).max(1);
        if wrap != self.wrap_width {
            self.wrap_width = wrap;
            self.lines.iter_mut().for_each(|l| l.wrap = None);
            self.rows = None;
        }
    }

    /// All visual rows at the current wrap width (cached).
    fn rows(&mut self) -> &[Row] {
        let width = self.wrap_width;
        let lines = &mut self.lines;
        self.rows.get_or_insert_with(|| {
            let mut rows = Vec::with_capacity(lines.len());
            for (i, line) in lines.iter_mut().enumerate() {
                let wrap = line.wrap.get_or_insert_with(|| text::wrap(&line.text, width));
                let n = wrap.len();
                rows.extend(wrap.iter().enumerate().map(|(k, &(start, end))| Row {
                    line: i,
                    start,
                    end,
                    last: k + 1 == n,
                }));
            }
            rows
        })
    }

    /// Index of the visual row holding the cursor.
    fn cursor_row(&mut self) -> usize {
        let c = self.cursor;
        self.rows()
            .partition_point(|r| (r.line, r.start) <= (c.line, c.col))
            .saturating_sub(1)
    }

    /// `text` with its markers expanded, in one pass: a pasted text that holds the words of a marker stays as it was pasted.
    /// An image's path is a word of its own (the message names the image by its word), so the text typed against an image
    /// marker is kept apart from the path.
    fn expand(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        let mut after_image = false;
        while !rest.is_empty() {
            let next = self
                .pastes
                .iter()
                .filter_map(|p| rest.find(&p.marker).map(|at| (at, p)))
                .min_by_key(|(at, _)| *at);
            let typed = slice_or_empty(rest, ..next.map_or(rest.len(), |(at, _)| at));
            if after_image && typed.chars().next().is_some_and(|c| !c.is_whitespace()) {
                out.push(' ');
            }
            out.push_str(typed);
            let Some((at, paste)) = next else {
                break;
            };
            let image = paste.marker.starts_with("[image");
            let apart = image || (after_image && typed.is_empty());
            if apart && out.chars().last().is_some_and(|c| !c.is_whitespace()) {
                out.push(' ');
            }
            out.push_str(&paste.text);
            after_image = image;
            rest = slice_or_empty(rest, at + paste.marker.len()..);
        }
        out
    }

    fn submit(&mut self) {
        self.submitted_shell = self.is_shell_line();
        let expanded = self.expand(&self.text());
        // A paste that was deleted again is no part of this prompt.
        let still_there = |mut pastes: Vec<String>| {
            pastes.retain(|paste| expanded.contains(paste.as_str()));
            pastes
        };
        self.submitted_pastes = still_there(std::mem::take(&mut self.live_pastes));
        self.submitted_inline = still_there(std::mem::take(&mut self.kept_inline));
        let text = expanded.trim().to_owned();
        // The markers' numbers start again with the next prompt, so a cut marker is kept as the text it stands for.
        self.killed = self.expand(&self.killed);
        self.load_text("", true);
        self.pastes.clear();
        self.paste_count = 0;
        self.image_count = 0;
        self.undo.clear();
        self.browsing = None;
        if !text.is_empty() {
            self.history.add(&text);
            self.submitted = Some(text);
        }
    }
}

impl Component for Editor {
    fn height(&mut self, width: u16) -> u16 {
        self.set_width(self.text_cols(width).1);
        let rows = u16::try_from(self.rows().len()).unwrap_or(u16::MAX);
        rows.min(self.max_rows).saturating_add(2)
    }

    fn render(&mut self, area: Rect, buf: &mut Buffer, theme: &Theme) {
        self.cursor_at = None;
        self.framed_bottom = None;
        if area.height < 3 || area.width < 2 {
            return;
        }
        let (inset, text_width) = self.text_cols(area.width);
        self.set_width(text_width);
        let cursor_row = self.cursor_row();
        let total = self.rows().len();
        let visible = total.min(usize::from(area.height - 2)).min(usize::from(self.max_rows));
        if cursor_row < self.scroll {
            self.scroll = cursor_row;
        } else if cursor_row >= self.scroll + visible {
            self.scroll = cursor_row + 1 - visible;
        }
        self.scroll = self.scroll.min(total - visible);
        let token = if self.is_shell_line() {
            Token::BashMode
        } else {
            self.border
        };
        let accent = theme.fg(Token::Accent);
        let marked = self.command_mark.clone().and_then(|r| {
            let (from, to) = (self.offset_pos(r.start), self.offset_pos(r.end));
            (from.line == to.line).then_some((from.line, from.col..to.col))
        });
        let (border, style) = (theme.fg(token), theme.fg(Token::Text));
        let framed = (inset > 0).then_some(self.frame.as_ref()).flatten();
        let (side_left, side_right) = framed.map_or_else(Default::default, |f| {
            let side = f.chrome.side();
            (format!("{side}  "), format!(" {side}"))
        });
        let width = usize::from(area.width);
        let below = total - self.scroll - visible;
        let bottom = area.y + 1 + u16::try_from(visible).unwrap_or(0);
        if let Some(frame) = framed {
            let row = |y| Rect::new(area.x, y, area.width, 1);
            draw_border(buf, row(area.y), frame, Edge::Top, theme, border);
            draw_border(buf, row(bottom), frame, Edge::Bottom, theme, border);
            for y in area.y + 1..bottom {
                buf.set_string(area.x, y, &side_left, border);
                buf.set_string(area.x + area.width - 2, y, &side_right, border);
            }
            self.framed_bottom = Some(bottom - area.y);
        } else {
            buf.set_string(area.x, area.y, scroll_border('↑', self.scroll, width), border);
            buf.set_string(area.x, bottom, scroll_border('↓', below, width), border);
        }
        let x0 = area.x + inset;
        for (i, row) in self.rows.iter().flatten().skip(self.scroll).take(visible).enumerate() {
            let y = area.y + 1 + u16::try_from(i).unwrap_or(0);
            let line = &self.lines[row.line].text;
            // The mark within this row, relative to the row's text.
            let mark = marked
                .as_ref()
                .filter(|(l, r)| *l == row.line && r.start < row.end && r.end > row.start)
                .map(|(_, r)| r.start.max(row.start) - row.start..r.end.min(row.end) - row.start);
            draw_row(
                buf,
                (x0, y, text_width),
                slice_or_empty(line, row.start..row.end),
                mark,
                [style, accent],
            );
            if self.scroll + i == cursor_row {
                let x = text::width(slice_or_empty(line, row.start..self.cursor.col));
                let x = u16::try_from(x).unwrap_or(0).min(text_width - 1);
                self.cursor_at = Some((inset + x, y - area.y));
            }
        }
    }

    fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> Handled {
        self.dispatch(key)
    }

    fn handle_paste(&mut self, text: &str) -> Handled {
        self.paste(text);
        Handled::Consumed
    }

    fn cursor(&self, area: Rect) -> Option<Position> {
        self.cursor_at.map(|(x, y)| Position::new(area.x + x, area.y + y))
    }
}

/// `text` without control characters, line breaks and tabs kept: what the prompt holds is sent as it is, and a control
/// character in it is not drawn, so nobody would see what goes out. Every text that is not typed passes here (a recalled
/// prompt, a dialog's line, a queued message taken back) or through `keys::clean_paste`.
fn without_controls(text: &str) -> String {
    text.chars()
        .filter(|&c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

/// Draws one visual row of the prompt text at `(x, y)` in at most `width` cells: the bytes `mark` of `text` in the
/// accent colour (`styles[1]`), the rest in `styles[0]`.
fn draw_row(
    buf: &mut Buffer,
    (x, y, width): (u16, u16, u16),
    text: &str,
    mark: Option<Range<usize>>,
    styles: [Style; 2],
) {
    let [text_style, accent] = styles;
    let parts = match mark {
        None => vec![(0..text.len(), text_style)],
        Some(mark) => vec![
            (0..mark.start, text_style),
            (mark.clone(), accent),
            (mark.end..text.len(), text_style),
        ],
    };
    let mut at = x;
    for (part, style) in parts {
        if part.is_empty() {
            continue;
        }
        let room = usize::from((x + width).saturating_sub(at));
        (at, _) = buf.set_stringn(at, y, slice_or_empty(text, part), room, style);
    }
}

/// A border of `width` cells, with ` ↑ N more ` centered when `hidden` rows are scrolled out (Pi's look).
fn scroll_border(arrow: char, hidden: usize, width: usize) -> String {
    if hidden == 0 {
        return "─".repeat(width);
    }
    let label = format!(" {arrow} {hidden} more ");
    let len = label.chars().count();
    if len + 2 > width {
        return label.chars().take(width).collect();
    }
    let left = (width - len) / 2;
    format!("{}{label}{}", "─".repeat(left), "─".repeat(width - left - len))
}

/// Draws `edge` of `frame` on the one-row `row`: items in their segment styles, rule cells and separators in `border`.
fn draw_border(buf: &mut Buffer, row: Rect, frame: &EditorFrame, edge: Edge, theme: &Theme, border: Style) {
    let mut x = row.x;
    for (text, seg) in frame
        .layout(edge, row.width)
        .map(|(runs, _)| runs)
        .into_iter()
        .flatten()
    {
        let style = seg.map_or(border, |s| {
            let style = theme.fg(s.token);
            if s.bold {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            }
        });
        buf.set_string(x, row.y, &text, style);
        x += u16::try_from(text::width(&text)).unwrap_or(0);
    }
}

#[cfg(test)]
mod hostile {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};

    use super::*;
    use crate::component::Component;

    /// One thing a user does to the prompt.
    #[derive(Debug, Clone)]
    enum Step {
        Key(KeyCode, KeyModifiers),
        Type(String),
        Paste(String),
    }

    fn step() -> impl Strategy<Value = Step> {
        let keys = [
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Enter,
            KeyCode::Char('a'),
            KeyCode::Char('b'),
            KeyCode::Char('e'),
            KeyCode::Char('k'),
            KeyCode::Char('u'),
            KeyCode::Char('w'),
            KeyCode::Char('/'),
        ];
        let mods = [
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SHIFT,
        ];
        prop_oneof![
            4 => (proptest::sample::select(keys.to_vec()), proptest::sample::select(mods.to_vec()))
                .prop_map(|(code, m)| Step::Key(code, m)),
            1 => hostile_text().prop_map(Step::Type),
            1 => hostile_text().prop_map(Step::Paste),
        ]
    }

    proptest! {
        #![proptest_config(cases())]

        /// Any run of keys, typing and pastes over hostile text, with the history recalled by Up and Down: the cursor
        /// stays inside the text on a character boundary, and nothing panics.
        #[test]
        fn cursor_stays_on_a_character_boundary(
            initial in hostile_text(),
            recalled in hostile_text(),
            steps in prop::collection::vec(step(), 0..40),
        ) {
            let mut editor = Editor::new();
            editor.history_mut().add(&recalled);
            editor.set_text(&initial);
            for s in steps {
                match s {
                    Step::Key(code, m) => {
                        let _ = editor.handle_key(KeyEvent::new(code, m));
                    }
                    Step::Type(t) => editor.insert_text(&t),
                    Step::Paste(t) => {
                        let _ = editor.handle_paste(&t);
                    }
                }
                let text = editor.text();
                let at = editor.cursor_offset();
                prop_assert!(at <= text.len(), "cursor {at} past the text of {} bytes", text.len());
                prop_assert!(text.is_char_boundary(at), "cursor {at} inside a character of {text:?}");
                prop_assert_eq!(&without_controls(&text), &text, "a control character in the prompt");
            }
        }
    }
}
