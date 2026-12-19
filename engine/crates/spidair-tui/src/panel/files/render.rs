//! What the Files tab draws: the two bars, the rule, the list or the search's results, the scrollbar column and the
//! two hint rows, with the small helpers they need — the bars' line editor, the body's row layout, the chips, the
//! marks' glyphs, the `…` cuts and the label a path is shown as.
//!
//! Everything here is pixels: the state lives in [`FilesView`] (its fields are
//! `pub(crate)` so this module can read them) and the keys that change it live beside it in `panel/side/files.rs`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{icons, search, walk};
use crate::panel::changes::{Change, ChangeKind};
use crate::panel::side::RenderCtx;
use crate::panel::side::files::{FilesView, Focus, GAP, MIN_ROWS, Mode};
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

/// Cells one level of the tree indents by.
const INDENT_STEP: u16 = 2;

/// Columns a row spends before its name: the fold chevron or the change mark, a space, the type glyph, a space.
const NAME_OFFSET: u16 = 4;

/// Cells of a name every row keeps whatever its depth, and the column the git letter reserves at the right edge.
const MIN_NAME: u16 = 4;

/// The indent of a row `depth` folders down in a body `width` cells wide: [`INDENT_STEP`] cells per level, capped so
/// the type glyph and at least [`MIN_NAME`] cells of the name always stay. At 30 columns a folder twelve deep draws its
/// rows at the cap rather than pushing the name off the edge: the indent stops growing, nothing is dropped.
fn indent_of(depth: usize, width: u16) -> u16 {
    let want = u16::try_from(depth).unwrap_or(u16::MAX).saturating_mul(INDENT_STEP);
    let keep = width.saturating_sub(NAME_OFFSET + 1 + MIN_NAME);
    want.min(keep).min(width / 2)
}

/// What the list painted under a row before the row was drawn: the selected row's text style (its background is
/// already across the full width) and whether the row is the selected one, which brightens the type glyph.
#[derive(Clone, Copy, Default)]
struct Paint {
    base: Style,
    selected: bool,
}

/// The text of a bar and its cursor (a byte index, always on a `char` boundary).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Edit {
    /// What has been typed.
    pub(crate) text: String,
    /// Where the cursor is, as a byte index.
    pub(crate) at: usize,
}

impl Edit {
    /// An editor holding `text`, its cursor at the end.
    pub(crate) fn new(text: impl Into<String>) -> Self {
        let text = text.into();
        Self { at: text.len(), text }
    }

    /// Inserts `c` at the cursor and steps past it.
    pub(crate) fn insert(&mut self, c: char) {
        self.text.insert(self.at, c);
        self.at += c.len_utf8();
    }

    /// Deletes the character before the cursor. False at the start of the text.
    pub(crate) fn backspace(&mut self) -> bool {
        let Some((before, _)) = slice_or_empty(&self.text, ..self.at).char_indices().next_back() else {
            return false;
        };
        self.text.remove(before);
        self.at = before;
        true
    }

    /// Deletes the character under the cursor. False at the end of the text.
    pub(crate) fn delete(&mut self) -> bool {
        if self.at >= self.text.len() {
            return false;
        }
        self.text.remove(self.at);
        true
    }

    /// Steps one character left. False at the start.
    pub(crate) fn left(&mut self) -> bool {
        match slice_or_empty(&self.text, ..self.at).char_indices().next_back() {
            Some((before, _)) => {
                self.at = before;
                true
            }
            None => false,
        }
    }

    /// Steps one character right. False at the end.
    pub(crate) fn right(&mut self) -> bool {
        match slice_or_empty(&self.text, self.at..).chars().next() {
            Some(c) => {
                self.at += c.len_utf8();
                true
            }
            None => false,
        }
    }
}

/// Where the body's rows go.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Slots {
    /// The path bar's row.
    pub(crate) path: Rect,
    /// The search chip and sort row.
    pub(crate) chips: Rect,
    /// The rule under the chips.
    pub(crate) rule: Rect,
    /// The list, or the search's results.
    pub(crate) list: Rect,
    /// The two rows at the foot: the range counter, then the keys.
    pub(crate) foot: [Rect; 2],
}

impl Slots {
    /// The layout of a body `area` rows high: the two bars and the rule at the top, the two hints at the foot, the
    /// list between them; a short body gives the list up first, then the rule and the hints.
    pub(crate) fn of(area: Rect) -> Self {
        let line = |dy: u16| {
            if dy < area.height {
                Rect::new(area.x, area.y + dy, area.width, 1)
            } else {
                Rect::new(area.x, area.y, 0, 0)
            }
        };
        let chrome = area.height >= MIN_ROWS;
        let foot_h = if chrome { 2 } else { 0 };
        let top = area.y + 3.min(area.height);
        let bottom = area.bottom().saturating_sub(foot_h).max(top);
        let foot = |i: u16| {
            if i < foot_h {
                line(area.height - foot_h + i)
            } else {
                Rect::new(area.x, area.y, 0, 0)
            }
        };
        Self {
            path: line(0),
            chips: line(1),
            rule: if area.height >= 3 {
                line(2)
            } else {
                Rect::new(area.x, area.y, 0, 0)
            },
            list: Rect::new(area.x, top, area.width, bottom - top),
            foot: [foot(0), foot(1)],
        }
    }
}

/// The home folder `~` stands for: `HOME`, else (Windows, where `HOME` is usually unset) `USERPROFILE`.
pub(crate) fn home_dir() -> Option<PathBuf> {
    ["HOME", "USERPROFILE"].into_iter().find_map(|key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|home| !home.as_os_str().is_empty())
    })
}

/// `dir` with the home folder written as `~`.
pub(crate) fn short_path(dir: &Path) -> String {
    let text = dir.to_string_lossy().into_owned();
    let Some(home) = home_dir() else {
        return text;
    };
    let home = home.to_string_lossy().trim_end_matches(['/', '\\']).to_owned();
    if text == home {
        return "~".to_owned();
    }
    match text.strip_prefix(&format!("{home}/")) {
        Some(rest) => format!("~/{rest}"),
        None => text,
    }
}

/// The one-column mark of a change kind.
fn mark(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "+",
        ChangeKind::Modified => "~",
        ChangeKind::Deleted => "-",
        ChangeKind::Renamed => ">",
        ChangeKind::Untracked => "?",
        ChangeKind::Conflicted => "!",
    }
}

/// The colour of a change kind's mark.
fn mark_token(kind: ChangeKind) -> Token {
    match kind {
        ChangeKind::Added | ChangeKind::Untracked => Token::Success,
        ChangeKind::Modified | ChangeKind::Renamed => Token::Warning,
        ChangeKind::Deleted | ChangeKind::Conflicted => Token::Error,
    }
}

/// The one-column git letter of a change kind, at the right edge (`M A D R U !`).
fn git_letter(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Added => "A",
        ChangeKind::Modified => "M",
        ChangeKind::Deleted => "D",
        ChangeKind::Renamed => "R",
        ChangeKind::Untracked => "U",
        ChangeKind::Conflicted => "!",
    }
}

/// `text` cut from the left to at most `max` columns, with a leading `…` when cut: the end of the path (the file
/// name) is what stays.
pub(crate) fn fit_left(text: &str, max: usize) -> String {
    if UnicodeWidthStr::width(text) <= max {
        return text.to_owned();
    }
    match max {
        0 => String::new(),
        1 => "…".to_owned(),
        _ => {
            let keep = max - 1;
            let mut used = 0;
            let mut tail: Vec<&str> = Vec::new();
            for grapheme in text.graphemes(true).rev() {
                let width = UnicodeWidthStr::width(grapheme);
                if used + width > keep {
                    break;
                }
                used += width;
                tail.push(grapheme);
            }
            let mut out = String::from("…");
            out.extend(tail.iter().rev().copied());
            out
        }
    }
}

/// A line made safe to draw: tabs become spaces, other control characters go.
pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\t' => Some("    ".to_owned()),
            c if c.is_control() => None,
            c => Some(c.to_string()),
        })
        .collect()
}

/// The spinner glyph of a running search: a still one with low motion.
fn spinner(now: Instant, epoch: Instant, low_motion: bool) -> char {
    const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    if low_motion {
        return FRAMES[0];
    }
    let step = now.saturating_duration_since(epoch).as_millis() / 80;
    FRAMES[usize::try_from(step % 10).unwrap_or(0)]
}

/// `text` made safe to draw (tabs as four spaces, other control characters dropped) and the byte index the cursor
/// `at` lands on in the result.
pub(crate) fn sanitize(text: &str, at: usize) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut cursor = None;
    for (index, c) in text.char_indices() {
        if index >= at && cursor.is_none() {
            cursor = Some(out.len());
        }
        match c {
            '\t' => out.push_str("    "),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    let end = out.len();
    (out, cursor.unwrap_or(end))
}

impl FilesView {
    /// The path bar: the `p` chip and the folder (or what is being typed in it), with the reason the last path did
    /// not go at the right edge.
    pub(crate) fn render_path(&self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.height == 0 {
            return;
        }
        let theme = cx.theme;
        let x = area.x + chip(buf, area, area.x, "p", false, theme) + GAP;
        let room = usize::from(area.right().saturating_sub(x));
        if room == 0 {
            return;
        }
        if self.focus == Focus::Path {
            path_field(buf, x, area.y, room, &self.edit, theme);
        } else {
            let shown = fit_left(&clean(&short_path(&self.dir)), room);
            buf.set_stringn(x, area.y, &shown, room, theme.fg(Token::Dim));
        }
        if let Some(error) = &self.error {
            let width = UnicodeWidthStr::width(error.as_str()).min(usize::from(area.width) / 2);
            if width > 0 {
                let at = area.right() - u16::try_from(width).unwrap_or(0);
                let shown = fit_left(error, width);
                buf.set_stringn(at, area.y, &shown, width, theme.fg(Token::Error));
            }
        }
    }

    /// The search row: the title chip (`name`, or the accent `contents`), the query or its placeholder, and the sort
    /// chip at the right.
    pub(crate) fn render_chips(&self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.height == 0 {
            return;
        }
        let theme = cx.theme;
        let mut x = area.x;
        if self.mode == Mode::Contents {
            buf.set_stringn(x, area.y, "⌕", 1, theme.fg(Token::Accent));
            x += 2;
        } else {
            x += chip(buf, area, x, "name", false, theme) + GAP;
        }
        // The sort label keeps the right edge only while the row is still readable before it: on a 21-column panel it
        // was drawn over the placeholder (`searsort: name`), so it gives the room to the query instead.
        let sort = format!("sort: {}", self.listing.sort_mode().label());
        let width = UnicodeWidthStr::width(sort.as_str()).min(usize::from(area.width) / 2);
        let at = area.right().saturating_sub(u16::try_from(width).unwrap_or(0));
        let sort_fits = width > 0 && at.saturating_sub(x) >= MIN_NAME + 4;
        let room = if sort_fits {
            usize::from(at.saturating_sub(x))
        } else {
            usize::from(area.right().saturating_sub(x))
        };
        let (text, cursor) = sanitize(&self.query.text, self.query.at);
        if text.is_empty() && self.focus != Focus::Search {
            buf.set_stringn(x, area.y, "search", room, theme.fg(Token::Dim));
        } else {
            let style = if self.focus == Focus::Search {
                Style::new().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            buf.set_stringn(x, area.y, &text, room, style);
            let column = UnicodeWidthStr::width(slice_or_empty(&text, ..cursor));
            if self.focus == Focus::Search && column < room {
                caret(buf, x + u16::try_from(column).unwrap_or(0), area.y, theme);
            }
        }
        if self.mode == Mode::Contents {
            let used = UnicodeWidthStr::width(text.as_str()).min(room);
            let at = x + u16::try_from(used).unwrap_or(0) + GAP;
            let fits = at + 12 <= area.right();
            if fits {
                chip(buf, area, at, "contents", true, theme);
            }
        }
        if sort_fits {
            buf.set_stringn(at, area.y, &sort, width, theme.fg(Token::Dim));
        }
    }

    /// The list: the rows of the folder, the `(empty folder)` state, the scrollbar column and the selection.
    pub(crate) fn render_list(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.height == 0 {
            return;
        }
        self.page = usize::from(area.height);
        if self.rows.is_empty() {
            let (text, token) = match &self.error {
                Some(error) => (clean(error), Token::Error),
                None => ("(empty folder)".to_owned(), Token::Dim),
            };
            let text = fit_left(&text, usize::from(area.width));
            let width = UnicodeWidthStr::width(text.as_str());
            let x = area.x + (area.width.saturating_sub(u16::try_from(width).unwrap_or(0))) / 2;
            buf.set_stringn(x, area.y + area.height / 2, &text, width, cx.theme.fg(token));
            self.window = walk::Window::of(0, self.page, 0);
            return;
        }
        let window = if self.follow {
            walk::Window::following(self.rows.len(), self.page, self.selected, self.scroll)
        } else {
            walk::Window::of(self.rows.len(), self.page, self.scroll)
        };
        self.follow = false;
        self.scroll = window.start;
        self.window = window;
        let width = if window.scrolled() {
            area.width.saturating_sub(1)
        } else {
            area.width
        };
        for row in window.range() {
            let Some(entry) = self.row_at(row).and_then(|index| self.listing.row(index)) else {
                continue;
            };
            let y = area.y + u16::try_from(row - window.start).unwrap_or(0);
            let paint = if row == self.selected {
                buf.set_style(Rect::new(area.x, y, area.width, 1), cx.theme.bg(Token::SelectedBg));
                Paint {
                    base: Style::new().fg(cx.theme.color(Token::Text)),
                    selected: true,
                }
            } else {
                Paint::default()
            };
            self.draw_row(buf, Rect::new(area.x, y, width, 1), entry, paint, cx.theme);
        }
        if window.scrolled() {
            draw_scrollbar(buf, area, window, cx.theme);
        }
    }

    /// The contents search: the status row with its counts, then a `path:line` row and the matching line under it for
    /// every match that streamed in.
    pub(crate) fn render_hits(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.height == 0 {
            return;
        }
        let (text, token) = self.status(cx);
        let width = usize::from(area.width);
        buf.set_stringn(
            area.x,
            area.y,
            fit_left(&clean(&text), width),
            width,
            cx.theme.fg(token),
        );
        let list = Rect::new(
            area.x,
            area.y + 2.min(area.height),
            area.width,
            area.height.saturating_sub(2),
        );
        self.page = usize::from(list.height / 2).max(1);
        if list.height == 0 {
            return;
        }
        let window = walk::Window::following(self.hits.len(), self.page, self.hit_at, self.hit_scroll);
        self.hit_scroll = window.start;
        for at in window.range() {
            let Some(hit) = self.hits.get(at) else { continue };
            let y = list.y + u16::try_from((at - window.start) * 2).unwrap_or(0);
            let base = if at == self.hit_at {
                buf.set_style(Rect::new(list.x, y, list.width, 1), cx.theme.bg(Token::SelectedBg));
                Style::new().fg(cx.theme.color(Token::Text))
            } else {
                Style::default()
            };
            let label = clean(&format!("{}:{}", hit.path, hit.line));
            buf.set_stringn(list.x, y, fit_left(&label, width), width, base);
            if y + 1 < list.bottom() {
                let indent = 2_u16.min(list.width);
                let room = usize::from(list.width.saturating_sub(indent));
                let text = fit_left(&clean(&hit.text), room);
                buf.set_stringn(list.x + indent, y + 1, &text, room, cx.theme.fg(Token::Dim));
            }
        }
    }

    /// The two rows at the foot: the visible range and the keys that matter in the state the tab is in.
    pub(crate) fn render_foot(&self, foot: [Rect; 2], buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let lines = if self.in_contents() {
            [
                "tab name · esc name · esc esc close".to_owned(),
                "esc stops the search mid-stream".to_owned(),
            ]
        } else if self.window.scrolled() {
            [
                self.window.counter_below(usize::from(self.listing.has_up())),
                "g/G ends · pgup/pgdn · wheel = 3 rows".to_owned(),
            ]
        } else {
            [
                "enter open · p path · / search · s sort".to_owned(),
                "h up · . session · r reload · space fold".to_owned(),
            ]
        };
        for (rect, text) in foot.iter().zip(lines) {
            if rect.height == 0 {
                continue;
            }
            // The panel's one foot convention: dim, cut with the ellipsis at the end (see `panel::side::foot_row`).
            crate::panel::side::foot_row(*rect, rect.y, buf, cx.theme, &text, Token::Dim);
        }
    }
}

/// Draws a chip (` p `, ` name `) into `area` from `x`, on the selected background or, when `active`, on the accent,
/// and returns the columns it took.
fn chip(buf: &mut Buffer, row: Rect, x: u16, label: &str, active: bool, theme: &Theme) -> u16 {
    let width = u16::try_from(UnicodeWidthStr::width(label)).unwrap_or(0) + 2;
    let max = row.right().saturating_sub(x);
    if width > max || max == 0 {
        return 0;
    }
    let style = if active {
        Style::new().bg(theme.color(Token::Accent)).fg(theme.color(Token::Text))
    } else {
        Style::new()
            .bg(theme.color(Token::SelectedBg))
            .fg(theme.color(Token::Muted))
    };
    buf.set_stringn(x, row.y, format!(" {label} "), usize::from(width), style);
    width
}

/// The path bar while it is edited: the text in a bracketed, reversed field `room` columns wide from `x`, with the caret
/// on the cell under the cursor. A long path scrolls so that the cursor stays in the field. Too narrow for a frame, it
/// draws nothing.
fn path_field(buf: &mut Buffer, x: u16, y: u16, room: usize, edit: &Edit, theme: &Theme) {
    if room < 3 {
        return;
    }
    let (text, cursor) = sanitize(&edit.text, edit.at);
    let inner = room - 2;
    let frame = Style::new().fg(theme.color(Token::Dim));
    buf.set_stringn(x, y, "[", 1, frame);
    buf.set_stringn(x + u16::try_from(room - 1).unwrap_or(0), y, "]", 1, frame);
    // The first character from which the cursor still fits in the field.
    let start = text
        .char_indices()
        .map(|(index, _)| index)
        .find(|&index| UnicodeWidthStr::width(slice_or_empty(&text, index..cursor)) < inner)
        .unwrap_or(cursor);
    let field = slice_or_empty(&text, start..);
    buf.set_stringn(x + 1, y, field, inner, Style::new().add_modifier(Modifier::REVERSED));
    let column = UnicodeWidthStr::width(slice_or_empty(&text, start..cursor));
    if column < inner {
        caret(buf, x + 1 + u16::try_from(column).unwrap_or(0), y, theme);
    }
}

/// Marks the cursor's cell: the selected background, and the character under it stays.
fn caret(buf: &mut Buffer, x: u16, y: u16, theme: &Theme) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_style(
            Style::new()
                .bg(theme.color(Token::SelectedBg))
                .add_modifier(Modifier::BOLD),
        );
    }
}

impl FilesView {
    /// Draws one list row on top of `paint`: the indentation, the fold chevron (folders) or the change mark (files),
    /// the one-cell type glyph, the name cut from the left, and the git letter at the right edge.
    fn draw_row(&self, buf: &mut Buffer, area: Rect, row: walk::Row<'_>, paint: Paint, theme: &Theme) {
        let Paint { base, selected } = paint;
        let entry = match row {
            walk::Row::Up => {
                // The way up is not a file: today's `  ..` row, dim, no type glyph and no git letter.
                buf.set_stringn(area.x + 2, area.y, "..", 2, base.patch(theme.fg(Token::Dim)));
                return;
            }
            walk::Row::Entry(entry) => entry,
        };

        let x = area.x.saturating_add(indent_of(entry.depth, area.width));

        // The change this file row wears, if any. A folder holds its change on the right edge instead.
        let change: Option<&Change> = (!entry.dir)
            .then(|| self.marks.files.get(&entry.name))
            .flatten()
            .and_then(|&index| self.changes.get(index));

        // Column `x`: the fold chevron for a folder, the prefix mark for a file.
        if entry.dir {
            let open = self.open.contains(&entry.path);
            buf.set_stringn(
                x,
                area.y,
                icons::chevron(open, self.icons),
                1,
                base.patch(theme.fg(Token::Muted)),
            );
        } else {
            let (glyph, token) =
                change.map_or((" ", Token::Dim), |change| (mark(change.kind), mark_token(change.kind)));
            buf.set_stringn(x, area.y, glyph, 1, base.patch(theme.fg(token)));
        }

        // Column `x + 2`: the type glyph, exactly one cell and never dropped; the selected row's glyph is accent.
        let open = entry.dir && self.open.contains(&entry.path);
        let kind_glyph = if entry.dir {
            icons::folder_glyph(self.icons, open)
        } else {
            icons::glyph(entry.kind, self.icons)
        };
        let kind_token = if selected {
            Token::Accent
        } else {
            icons::token(entry.kind)
        };
        buf.set_stringn(
            x.saturating_add(2),
            area.y,
            kind_glyph,
            1,
            base.patch(theme.fg(kind_token)),
        );

        // Column `x + 4`: the name, cut from the left when it does not fit; the git letter keeps the last column.
        let name_x = x.saturating_add(NAME_OFFSET);
        let name_off = usize::from(name_x.saturating_sub(area.x));
        let right: Option<(&str, Token)> = if entry.dir {
            self.marks.dirs.contains(&entry.name).then_some(("●", Token::Dim))
        } else {
            change.map(|change| (git_letter(change.kind), mark_token(change.kind)))
        };
        let room = usize::from(area.width).saturating_sub(name_off).saturating_sub(1);
        let name = fit_left(&clean(&entry.name), room);
        let name_style = if selected {
            base
        } else {
            base.patch(theme.fg(Token::Dim))
        };
        buf.set_stringn(name_x, area.y, &name, room, name_style);

        if let Some((letter, token)) = right {
            let x = area.right().saturating_sub(1);
            buf.set_stringn(x, area.y, letter, 1, base.patch(theme.fg(token)));
        }
    }
}

/// The scrollbar column of a windowed list: `scrollbarTrack` for the track, `scrollbarThumb` for the thumb.
fn draw_scrollbar(buf: &mut Buffer, area: Rect, window: walk::Window, theme: &Theme) {
    let x = area.right().saturating_sub(1);
    let (top, size) = window.thumb(usize::from(area.height));
    for row in 0..usize::from(area.height) {
        let thumb = row >= top && row < top + size;
        let (glyph, token) = if thumb {
            ("█", Token::ScrollbarThumb)
        } else {
            ("░", Token::ScrollbarTrack)
        };
        buf.set_stringn(x, area.y + u16::try_from(row).unwrap_or(0), glyph, 1, theme.fg(token));
    }
}

impl FilesView {
    /// The contents search's status line: what it is doing, and the counts it has.
    fn status(&self, cx: &RenderCtx<'_>) -> (String, Token) {
        if let Some(err) = &self.error {
            return (format!("search failed: {err}"), Token::Error);
        }
        let live = self.live.as_ref();
        let matches = format!(
            "{} match{}",
            self.hits.len(),
            if self.hits.len() == 1 { "" } else { "es" }
        );
        let counts = match live.and_then(search::Running::files) {
            Some(files) => format!("{} files · {matches}", walk::thousands(files)),
            None => matches,
        };
        if live.is_some_and(search::Running::running) {
            let spin = spinner(cx.now, self.epoch, cx.low_motion);
            return (format!("{spin} searching contents… {counts}"), Token::Dim);
        }
        let text = if live.is_some_and(search::Running::capped) {
            format!("{counts} · stopped at {}", walk::thousands(search::MAX_HITS))
        } else {
            counts
        };
        (text, Token::Dim)
    }
}

impl FilesView {
    /// Draws the whole body: the two bars, the rule, the list or the search's results, and the foot. The workers are
    /// drained first, so nothing a thread sent waits for the next frame.
    pub(crate) fn draw(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let slots = Slots::of(area);
        self.slots = slots;
        self.render_path(slots.path, buf, cx);
        self.render_chips(slots.chips, buf, cx);
        if slots.rule.height > 0 {
            let rule = "─".repeat(usize::from(slots.rule.width));
            buf.set_stringn(
                slots.rule.x,
                slots.rule.y,
                &rule,
                usize::from(slots.rule.width),
                cx.theme.fg(Token::BorderMuted),
            );
        }
        if self.in_contents() {
            self.render_hits(slots.list, buf, cx);
        } else {
            self.render_list(slots.list, buf, cx);
        }
        self.render_foot(slots.foot, buf, cx);
    }

    /// How much there is, as the header says it: the folder's entries, or the files and matches of a contents search.
    pub(crate) fn count_label(&self) -> String {
        if self.in_contents() {
            let matches = format!("{} matches", self.hits.len());
            return match self.live.as_ref().and_then(search::Running::files) {
                Some(files) => format!("{} files · {matches}", walk::thousands(files)),
                None => matches,
            };
        }
        let children = self.rows.len().saturating_sub(usize::from(self.listing.has_up()));
        format!("{} entries", walk::thousands(children))
    }

    /// The row under screen row `y` of the last frame: a hit of the contents search, or a row of the folder. `None`
    /// over the bars, the foot, below the last row, and — in a contents search — over the status rows the frame draws
    /// above the first hit and below the last one.
    pub(crate) fn row_at_point(&self, y: u16) -> Option<usize> {
        let list = self.slots.list;
        if list.height == 0 || y < list.y || y >= list.bottom() {
            return None;
        }
        if self.in_contents() {
            // The hits are drawn from the third row of the list slot (two status rows sit above them), two rows a hit:
            // the row drawn for hit `n` is `list.y + 2 + 2n`, and its matching line is the row under it.
            let offset = usize::from(y - list.y).checked_sub(2)?;
            let at = self.hit_scroll + offset / 2;
            return (at < self.hits.len()).then_some(at);
        }
        let at = self.window.start + usize::from(y - list.y);
        (at < self.seen()).then_some(at)
    }
}

/// What the shown folder's children have changed: the changed files by name, and the child folders holding a change.
#[derive(Debug, Default)]
pub(crate) struct Marks {
    /// File name in the shown folder → its index in the change list.
    pub(crate) files: HashMap<String, usize>,
    /// Child folders holding a changed path.
    pub(crate) dirs: HashSet<String>,
}

/// The child of `folder` a change path is under: its name, and whether the change is deeper (so the row is the folder
/// on the way rather than the file itself).
fn child_of(folder: &Path, target: &Path) -> Option<(String, bool)> {
    let rel = target.strip_prefix(folder).ok()?;
    let mut parts = rel.components();
    let name = parts.next()?.as_os_str().to_string_lossy().into_owned();
    Some((name, parts.next().is_some()))
}

impl FilesView {
    /// The marks of the shown folder, from the change list: one pass over the changes, comparing absolute paths, so
    /// marking a folder of ten thousand entries costs the change list and never the rows.
    pub(crate) fn rebuild_marks(&mut self) {
        let mut marks = Marks::default();
        for (index, change) in self.changes.iter().enumerate() {
            let target = self.root.join(Path::new(&change.path));
            let Some((name, nested)) = child_of(&self.dir, &target) else {
                continue;
            };
            if nested {
                marks.dirs.insert(name);
            } else {
                marks.files.insert(name, index);
            }
        }
        self.marks = marks;
    }
}

#[cfg(test)]
mod hostile {
    use proptest::prelude::*;
    use spidair_testkit::hostile::{cases, hostile_text};
    use unicode_width::UnicodeWidthStr;

    use super::*;

    proptest! {
        #![proptest_config(cases())]

        /// A Files row name cut from the left fits its room, for any text.
        #[test]
        fn fit_left_fits_the_room(text in hostile_text(), max in 0usize..60) {
            prop_assert!(UnicodeWidthStr::width(fit_left(&text, max).as_str()) <= max);
        }

    }
}
