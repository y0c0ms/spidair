//! What the Files tab draws in its list and at its foot: the folder's rows, the menu of roots, the matches of a search by name, or the
//! lines of a contents search; the scrollbar column and the two hint rows. The bars above the list are drawn by
//! [`super::bars`]. Helpers here: the field editor, the body's row layout, the marks' glyphs, the `…` cuts and the
//! label a path is shown as.
//!
//! Everything here is pixels: the state lives in [`FilesView`] (its fields are `pub(crate)` so this module can read
//! them) and the keys that change it live in `panel/side/files`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::bars::{cells, chrome_of};
use super::icons::chrome;
use super::{icons, search, walk};
use crate::panel::changes::{Change, ChangeKind};
use crate::panel::side::RenderCtx;
use crate::panel::side::files::{FilesView, Focus, Showing};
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

/// The paint of the row `row` of the list: the selected one takes the selection background across its width.
fn select_paint(buf: &mut Buffer, row: Rect, selected: bool, theme: &Theme) -> Paint {
    if !selected {
        return Paint::default();
    }
    buf.set_style(row, theme.bg(Token::SelectedBg));
    Paint {
        base: Style::new().fg(theme.color(Token::Text)),
        selected: true,
    }
}

/// The most characters a paste puts in a field.
const PASTE: usize = 4096;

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

    /// Pasted text goes in at the cursor, in one line: no path or query is longer than [`PASTE`], and the rest of a paste by
    /// mistake is left out.
    pub(crate) fn paste(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()).take(PASTE) {
            self.insert(c);
        }
    }

    /// A key of a one-line field: typing, deleting, moving the cursor. False for any other key.
    pub(crate) fn key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Backspace => _ = self.backspace(),
            KeyCode::Delete => _ = self.delete(),
            KeyCode::Left => _ = self.left(),
            KeyCode::Right => _ = self.right(),
            KeyCode::Home => self.at = 0,
            KeyCode::End => self.at = self.text.len(),
            KeyCode::Char(c) if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() => self.insert(c),
            _ => return false,
        }
        true
    }
}

/// Where the body's rows go: the four bars at the top, the rule under them when there is room, the list, the act row
/// and the two hints at the foot. A short body gives the list up first, then the act row, then the hints.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Slots {
    /// The roots row.
    pub(crate) roots: Rect,
    /// The breadcrumb (or the path field).
    pub(crate) crumbs: Rect,
    /// The search field.
    pub(crate) search: Rect,
    /// The filters row.
    pub(crate) filters: Rect,
    /// The rule under the bars.
    pub(crate) rule: Rect,
    /// The list, or the search's results.
    pub(crate) list: Rect,
    /// The act row under the list.
    pub(crate) act: Rect,
    /// The two rows at the foot: the range counter (or the matches), then the keys.
    pub(crate) foot: [Rect; 2],
}

impl Slots {
    /// The layout of a body `area` rows high (see [`Slots`]).
    pub(crate) fn of(area: Rect) -> Self {
        let height = area.height;
        let line = |dy: u16| {
            if dy < height {
                Rect::new(area.x, area.y + dy, area.width, 1)
            } else {
                Rect::new(area.x, area.y, 0, 0)
            }
        };
        let none = Rect::new(area.x, area.y, 0, 0);
        let foot_rows = match height {
            0..=8 => 0,
            9..=11 => 1,
            _ => 2,
        };
        let act_rows = u16::from(height >= 12);
        let rule_row = 4;
        let list_top = if height > rule_row {
            rule_row + 1
        } else {
            height.min(rule_row)
        };
        let list_end = height.saturating_sub(foot_rows + act_rows).max(list_top);
        Self {
            roots: line(0),
            crumbs: line(1),
            search: line(2),
            filters: line(3),
            rule: if height > rule_row { line(rule_row) } else { none },
            list: Rect::new(area.x, area.y + list_top, area.width, list_end - list_top),
            act: if act_rows > 0 { line(list_end) } else { none },
            foot: [
                if foot_rows > 0 { line(height - foot_rows) } else { none },
                if foot_rows > 1 { line(height - 1) } else { none },
            ],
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
        // A new file wears the status line's `+`, the same sign for added and untracked files everywhere.
        ChangeKind::Added | ChangeKind::Untracked => "+",
        ChangeKind::Modified => "~",
        ChangeKind::Deleted => "-",
        ChangeKind::Renamed => ">",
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
/// name) is what stays. Only paths whose tail matters are cut this way; names, notices, status lines and snippets are
/// cut on the right with [`fit_right`].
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

/// `text` cut on the right to at most `max` columns, with a trailing `…` when cut: the start of a name, notice, status
/// line or snippet is what stays.
pub(crate) fn fit_right(text: &str, max: usize) -> String {
    if UnicodeWidthStr::width(text) <= max {
        return text.to_owned();
    }
    match max {
        0 => String::new(),
        1 => "…".to_owned(),
        _ => {
            let keep = max - 1;
            let mut used = 0;
            let mut out = String::new();
            for grapheme in text.graphemes(true) {
                let width = UnicodeWidthStr::width(grapheme);
                if used + width > keep {
                    break;
                }
                used += width;
                out.push_str(grapheme);
            }
            out.push('…');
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

/// A one-line field `room` cells wide from `at`: `[`, the text and `]`, in the colour and text style `style` gives (the
/// frame's token, the text's modifier). The text scrolls so that the caret, the cell under the cursor, stays in view.
/// Narrower than a frame (three cells), it draws nothing.
pub(crate) fn field(
    buf: &mut Buffer,
    at: (u16, u16),
    room: usize,
    edit: &Edit,
    style: (Token, Modifier),
    theme: &Theme,
) {
    if room < 3 {
        return;
    }
    let (x, y) = at;
    let (frame, text_style) = style;
    let frame_style = Style::new().fg(theme.color(frame));
    let (text, cursor) = sanitize(&edit.text, edit.at);
    let inner = room - 2;
    buf.set_stringn(x, y, "[", 1, frame_style);
    buf.set_stringn(x + u16::try_from(room - 1).unwrap_or(0), y, "]", 1, frame_style);
    let start = field_start(&text, cursor, inner);
    let shown = slice_or_empty(&text, start..);
    buf.set_stringn(x + 1, y, shown, inner, Style::new().add_modifier(text_style));
    let column = UnicodeWidthStr::width(slice_or_empty(&text, start..cursor));
    if column < inner {
        caret(buf, x + 1 + u16::try_from(column).unwrap_or(0), y, theme);
    }
}

/// The first byte from which the text up to the cursor fits in `inner` columns. Walked back from the cursor, so a long
/// text is measured once and not once for every character cut from its front.
fn field_start(text: &str, cursor: usize, inner: usize) -> usize {
    let (mut start, mut used) = (cursor, 0);
    for (index, c) in slice_or_empty(text, 0..cursor).char_indices().rev() {
        used += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used >= inner {
            break;
        }
        start = index;
    }
    start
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

/// Draws `text` centred in `area`, cut to its width: the state a list shows instead of rows.
fn draw_notice(area: Rect, buf: &mut Buffer, theme: &Theme, text: &str, token: Token) {
    let text = fit_right(&clean(text), usize::from(area.width));
    let width = cells(&text);
    let x = area.x + area.width.saturating_sub(width) / 2;
    buf.set_stringn(x, area.y + area.height / 2, &text, usize::from(width), theme.fg(token));
}

/// Draws a path with the characters at `hit` (indices into the characters of `rel`) in the accent: the path is cut
/// from the left to `room` cells, as [`fit_left`] does, and the highlight follows the cut.
fn draw_path(buf: &mut Buffer, at: (u16, u16), room: usize, rel: &str, hit: &[usize], style: (Style, &Theme)) {
    let (base, theme) = style;
    let text = clean(rel);
    let shown = fit_left(&text, room);
    let total = text.chars().count();
    let (mut x, body, skip) = if shown == text {
        (at.0, shown.as_str(), 0)
    } else {
        let tail = shown.chars().count().saturating_sub(1);
        buf.set_stringn(at.0, at.1, "…", 1, base.patch(theme.fg(Token::Dim)));
        (
            at.0 + 1,
            shown.get('…'.len_utf8()..).unwrap_or(""),
            total.saturating_sub(tail),
        )
    };
    let highlight = base.patch(Style::new().fg(theme.color(Token::Accent)).add_modifier(Modifier::BOLD));
    for (index, c) in body.chars().enumerate() {
        let w = cells(c.encode_utf8(&mut [0; 4]));
        let style = if hit.binary_search(&(skip + index)).is_ok() {
            highlight
        } else {
            base
        };
        buf.set_stringn(x, at.1, c.to_string(), usize::from(w), style);
        x += w;
    }
}

impl FilesView {
    /// Draws the whole body: the bars, the rule, the list (or the menu, or the matches, or the lines of a search), the
    /// act row and the foot. The workers are drained first, so nothing a thread sent waits for the next frame.
    pub(crate) fn draw(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let slots = Slots::of(area);
        self.slots = slots;
        self.draw_bars(&slots, buf, cx);
        if slots.rule.height > 0 {
            let rule = "─".repeat(usize::from(slots.rule.width));
            buf.set_stringn(
                slots.rule.x,
                slots.rule.y,
                &rule,
                usize::from(slots.rule.width),
                cx.theme.fg(Token::Border),
            );
        }
        match self.showing() {
            Showing::Contents => self.render_hits(slots.list, buf, cx),
            Showing::Names => self.render_names(slots.list, buf, cx),
            Showing::Tree | Showing::Menu => self.render_list(slots.list, buf, cx),
        }
        if slots.act.height > 0 {
            self.draw_acts(slots.act, buf, cx);
        }
        self.render_foot(slots.foot, buf, cx);
    }

    /// The window the list shows of `total` rows, following the selection when it moved.
    fn window_for(&mut self, total: usize) -> walk::Window {
        let window = if self.follow {
            walk::Window::following(total, self.page, self.selected, self.scroll)
        } else {
            walk::Window::of(total, self.page, self.scroll)
        };
        self.follow = false;
        self.scroll = window.start;
        self.window = window;
        window
    }

    /// The list of the folder, or the menu of roots while one is open: the rows, the `(empty folder)` state, the
    /// scrollbar column and the selection.
    pub(crate) fn render_list(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.height == 0 {
            return;
        }
        self.page = usize::from(area.height);
        if self.showing() == Showing::Menu {
            self.render_menu(area, buf, cx);
            return;
        }
        if self.rows.is_empty() {
            let (text, token) = match &self.read_error {
                Some(error) => (error.clone(), Token::Error),
                // The rows are cleared when a folder is gone to: until its read answers, nothing says it is empty, and a
                // read that takes a while says so.
                // Short enough for the narrowest column.
                None if self.does_not_answer() => ("no answer yet from this folder".to_owned(), Token::Warning),
                None if self.reads_slowly() => ("reading the folder…".to_owned(), Token::Dim),
                None if self.is_reading() => (String::new(), Token::Dim),
                None => ("(empty folder)".to_owned(), Token::Dim),
            };
            draw_notice(area, buf, cx.theme, &text, token);
            self.window = walk::Window::of(0, self.page, 0);
            return;
        }
        let window = self.window_for(self.rows.len());
        let width = if window.scrolled() {
            area.width.saturating_sub(2)
        } else {
            area.width
        };
        for row in window.range() {
            let Some(entry) = self.row_at(row).and_then(|index| self.listing.row(index)) else {
                continue;
            };
            let y = area.y + u16::try_from(row - window.start).unwrap_or(0);
            let paint = select_paint(buf, Rect::new(area.x, y, area.width, 1), row == self.selected, cx.theme);
            self.draw_row(buf, Rect::new(area.x, y, width, 1), entry, paint, cx.theme);
        }
        if window.scrolled() {
            draw_scrollbar(buf, area, window, cx.theme);
        }
    }

    /// The menu of roots: one row per root, its glyph and label, and its folder dim after it.
    fn render_menu(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let menu = self.menu_roots();
        if menu.is_empty() {
            draw_notice(area, buf, cx.theme, "no other roots", Token::Dim);
            self.window = walk::Window::of(0, self.page, 0);
            return;
        }
        let window = self.window_for(menu.len());
        let width = if window.scrolled() {
            area.width.saturating_sub(2)
        } else {
            area.width
        };
        for at in window.range() {
            let Some(target) = menu.get(at).and_then(|&index| self.roots.get(index)) else {
                continue;
            };
            let y = area.y + u16::try_from(at - window.start).unwrap_or(0);
            let paint = select_paint(buf, Rect::new(area.x, y, area.width, 1), at == self.selected, cx.theme);
            // The label is cut with `…` when it is wider than the menu, and the folder then has no room left.
            let label = fit_right(
                &format!(
                    "{} {}",
                    chrome(chrome_of(target.kind), self.icons),
                    self.root_text(target)
                ),
                usize::from(width),
            );
            buf.set_stringn(area.x, y, &label, usize::from(width), paint.base);
            let label_w = cells(&label) + 2;
            let room = usize::from(width.saturating_sub(label_w));
            if room > 0 {
                let folder = fit_left(&short_path(&target.path), room);
                buf.set_stringn(
                    area.x + label_w,
                    y,
                    &folder,
                    room,
                    paint.base.patch(cx.theme.fg(Token::Dim)),
                );
            }
        }
        if window.scrolled() {
            draw_scrollbar(buf, area, window, cx.theme);
        }
    }

    /// The matches of the name search: one row per path, its glyph, the path with the matched characters in the accent (the end
    /// of a long path stays), and the git letter of a change at the right edge.
    fn render_names(&mut self, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
        if area.height == 0 {
            return;
        }
        self.page = usize::from(area.height);
        if self.found.is_empty() {
            let text = if self.names_busy() {
                format!("searching {}…", self.scope_name())
            } else if self.search_stopped {
                "the search was stopped: r starts it again".to_owned()
            } else {
                format!(
                    "no path matches \"{}\" in {}",
                    self.query.text.trim(),
                    self.scope_name()
                )
            };
            draw_notice(area, buf, cx.theme, &text, Token::Dim);
            self.window = walk::Window::of(0, self.page, 0);
            return;
        }
        let window = self.window_for(self.found.len());
        let width = if window.scrolled() {
            area.width.saturating_sub(2)
        } else {
            area.width
        };
        for at in window.range() {
            let y = area.y + u16::try_from(at - window.start).unwrap_or(0);
            let row = Rect::new(area.x, y, width, 1);
            let paint = select_paint(buf, Rect::new(area.x, y, area.width, 1), at == self.selected, cx.theme);
            self.draw_found(buf, row, at, paint, cx.theme);
        }
        if window.scrolled() {
            draw_scrollbar(buf, area, window, cx.theme);
        }
    }

    /// One match row: the type glyph of the path, the path, and the git letter of the change it carries.
    fn draw_found(&self, buf: &mut Buffer, row: Rect, at: usize, paint: Paint, theme: &Theme) {
        let Some(found) = self.found.get(at) else {
            return;
        };
        let Some(entry) = self.index.entries.get(found.at) else {
            return;
        };
        let Paint { base, selected } = paint;
        let name = entry.rel.rsplit('/').next().unwrap_or(entry.rel.as_str());
        let kind = icons::kind_of(name, entry.dir, Path::new(""));
        let glyph = if entry.dir {
            icons::folder_glyph(self.icons, false)
        } else {
            icons::glyph(kind, self.icons)
        };
        let glyph_token = if selected { Token::Accent } else { icons::token(kind) };
        buf.set_stringn(row.x, row.y, glyph, 1, base.patch(theme.fg(glyph_token)));
        let change = self
            .change_key(&entry.rel)
            .and_then(|key| self.changed.get(&key))
            .and_then(|&index| self.changes.get(index));
        let reserve = if change.is_some() { 2 } else { 0 };
        let room = usize::from(row.width.saturating_sub(2 + reserve));
        draw_path(buf, (row.x + 2, row.y), room, &entry.rel, &found.hit, (base, theme));
        if let Some(change) = change {
            let x = row.right().saturating_sub(1);
            buf.set_stringn(
                x,
                row.y,
                git_letter(change.kind),
                1,
                base.patch(theme.fg(mark_token(change.kind))),
            );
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
            fit_right(&clean(&text), width),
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
        // The text keeps a blank column before the scrollbar, as the list's rows do.
        let text_w = if window.scrolled() {
            list.width.saturating_sub(2)
        } else {
            list.width
        };
        for at in window.range() {
            let Some(hit) = self.hits.get(at) else { continue };
            let y = list.y + u16::try_from((at - window.start) * 2).unwrap_or(0);
            // A hit is two rows, its `path:line` and its line, and the selection paints both.
            let span = if y + 1 < list.bottom() { 2 } else { 1 };
            let paint = select_paint(buf, Rect::new(list.x, y, list.width, span), at == self.hit_at, cx.theme);
            let label = clean(&format!("{}:{}", hit.path, hit.line));
            buf.set_stringn(
                list.x,
                y,
                fit_left(&label, usize::from(text_w)),
                usize::from(text_w),
                paint.base,
            );
            if span == 2 {
                let indent = 2_u16.min(text_w);
                let room = usize::from(text_w.saturating_sub(indent));
                let text = fit_right(&clean(&hit.text), room);
                buf.set_stringn(
                    list.x + indent,
                    y + 1,
                    &text,
                    room,
                    paint.base.patch(cx.theme.fg(Token::Dim)),
                );
            }
        }
        if window.scrolled() {
            draw_scrollbar(buf, list, window, cx.theme);
        }
    }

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
            if self.does_not_answer() {
                return (format!("{spin} no answer yet from {}", self.scope_name()), Token::Dim);
            }
            return (format!("{spin} searching {}… {counts}", self.scope_name()), Token::Dim);
        }
        let text = if live.is_some_and(search::Running::stopped) {
            format!("{counts} · stopped")
        } else if live.is_some_and(search::Running::capped) {
            format!("{counts} · stopped at {}", walk::thousands(search::MAX_HITS))
        } else {
            counts
        };
        (text, Token::Dim)
    }

    /// Whether a contents search is what shows, and it still streams.
    fn searching_contents(&self) -> bool {
        self.showing() == Showing::Contents && self.live.as_ref().is_some_and(search::Running::running)
    }

    /// The second hint row of the tree: the pin key that applies (`x` with the folder it unpins, or `+`), the moves of a
    /// pinned root while the view is in one, and the keys that act on the list.
    fn pin_hint(&self) -> String {
        let pin = match self.unpins() {
            Some(path) => format!("x unpins {}", crate::panel::side::files::roots::folder_name(&path)),
            None => "+ or alt+p pins".to_owned(),
        };
        let moves = if self.lit_pin().is_some() {
            " · alt+←/→ move the pin"
        } else {
            ""
        };
        format!("{pin}{moves} · . session · c changed · s sort · r reload")
    }

    /// The two rows at the foot: the visible range (or the counts of a search) and the keys that matter in the state the
    /// tab is in.
    pub(crate) fn render_foot(&self, foot: [Rect; 2], buf: &mut Buffer, cx: &RenderCtx<'_>) {
        let mut lines = if self.focus == Focus::Search {
            [
                if self.showing() == Showing::Names {
                    self.names_status(cx)
                } else {
                    format!(
                        "typing searches {} and its subfolders · tab names or contents · ↑↓ results",
                        self.scope_name()
                    )
                },
                if self.showing() == Showing::Names && self.names_busy() || self.searching_contents() {
                    "enter opens · ↑↓ results · esc stops the search".to_owned()
                } else if self.showing() == Showing::Names && self.index.truncated {
                    "open a subfolder to search the rest · enter opens".to_owned()
                } else if self.pins().contains(&self.dir) {
                    "enter opens · shift+enter sets the root · esc gives the keys back".to_owned()
                } else {
                    "enter opens · shift+enter sets the root · alt+p pins · esc gives the keys back".to_owned()
                },
            ]
        } else {
            match self.showing() {
                Showing::Contents => [
                    "tab names · esc gives the keys back · enter opens the line".to_owned(),
                    if self.searching_contents() {
                        "in the search field, esc stops the search".to_owned()
                    } else {
                        String::new()
                    },
                ],
                Showing::Names => [
                    self.names_status(cx),
                    if self.search_stopped {
                        "r searches again · enter opens · @ attaches".to_owned()
                    } else if self.index.truncated {
                        "open a subfolder to search the rest · enter opens".to_owned()
                    } else {
                        "enter opens · @ attaches · tab contents · esc gives the keys back".to_owned()
                    },
                ],
                Showing::Menu => [
                    "enter opens the root · esc closes the menu".to_owned(),
                    "1-9 choose a root · ↑↓ move".to_owned(),
                ],
                Showing::Tree if self.window.scrolled() => [
                    self.window.counter_below(usize::from(self.listing.has_up())),
                    "g/G ends · pgup/pgdn · enter open · / search".to_owned(),
                ],
                Showing::Tree => [
                    "enter open · / search · ctrl+p anywhere · shift+enter root · 1-9 roots · ctrl+l path".to_owned(),
                    self.pin_hint(),
                ],
            }
        };
        if self.already_pinned {
            "already pinned · x unpins".clone_into(&mut lines[0]);
        }
        for (rect, text) in foot.iter().zip(lines) {
            if rect.height == 0 {
                continue;
            }
            // The panel's one foot convention: dim, cut with the ellipsis at the end (see `panel::side::foot_row`).
            crate::panel::side::foot_row(*rect, rect.y, buf, cx.theme, &text, Token::Dim);
        }
    }

    /// What the name search says of itself: the folder and how far it is while it runs, then the matches and the paths it
    /// looked through, and that it was cut short when it was.
    fn names_status(&self, cx: &RenderCtx<'_>) -> String {
        let name = self.scope_name();
        let total = self.names_total();
        let matches = format!("{} match{}", walk::thousands(total), if total == 1 { "" } else { "es" });
        let scanned = walk::thousands(self.index.entries.len());
        if self.names_busy() {
            let spin = spinner(cx.now, self.epoch, cx.low_motion);
            return format!("{spin} searching {name}… {scanned} scanned · {matches}");
        }
        if self.search_stopped {
            return format!("stopped after {scanned} paths of {name} · {matches}");
        }
        if self.index.truncated {
            return format!("cut at {scanned} paths · {matches} in {name}");
        }
        let best = if total > self.found.len() {
            format!(" · the best {} are listed", walk::thousands(self.found.len()))
        } else {
            String::new()
        };
        format!("{matches} in {name} · {scanned} paths{best}")
    }

    /// How much there is, as the header says it: the folder's entries, the matches of a name search, the roots of a menu,
    /// or the files and matches of a contents search.
    pub(crate) fn count_label(&self) -> String {
        match self.showing() {
            Showing::Contents => {
                let matches = format!("{} matches", self.hits.len());
                match self.live.as_ref().and_then(search::Running::files) {
                    Some(files) => format!("{} files · {matches}", walk::thousands(files)),
                    None => matches,
                }
            }
            Showing::Names => format!("{} matches", walk::thousands(self.names_total())),
            Showing::Menu => format!("{} roots", self.menu_roots().len()),
            Showing::Tree => {
                let children = self.rows.len().saturating_sub(usize::from(self.listing.has_up()));
                format!("{} entries", walk::thousands(children))
            }
        }
    }

    /// The row under screen row `y` of the last frame: a hit of the contents search, or a row of the list. `None` over
    /// the bars, the foot, below the last row, and — in a contents search — over the status rows the frame draws above
    /// the first hit and below the last one.
    pub(crate) fn row_at_point(&self, y: u16) -> Option<usize> {
        let list = self.slots.list;
        if list.height == 0 || y < list.y || y >= list.bottom() {
            return None;
        }
        if self.showing() == Showing::Contents {
            // The hits are drawn from the third row of the list slot (two status rows sit above them), two rows a hit:
            // the row drawn for hit `n` is `list.y + 2 + 2n`, and its matching line is the row under it.
            let offset = usize::from(y - list.y).checked_sub(2)?;
            let at = self.hit_scroll + offset / 2;
            return (at < self.hits.len()).then_some(at);
        }
        let at = self.window.start + usize::from(y - list.y);
        (at < self.seen()).then_some(at)
    }

    /// Draws one tree row on top of `paint`: the indentation, the fold chevron (folders) or the change mark (files), the
    /// one-cell type glyph, the name cut on the right, and the git letter at the right edge with a one-cell gutter.
    fn draw_row(&self, buf: &mut Buffer, area: Rect, row: walk::Row<'_>, paint: Paint, theme: &Theme) {
        let Paint { base, selected } = paint;
        let entry = match row {
            walk::Row::Up => {
                // The way up is not a file: a dim `..` row, with no type glyph and no git letter.
                buf.set_stringn(area.x + 2, area.y, "..", 2, base.patch(theme.fg(Token::Dim)));
                return;
            }
            walk::Row::Entry(entry) => entry,
        };

        let x = area.x.saturating_add(indent_of(entry.depth, area.width));

        // The change this file row wears, if any. A folder holds its change on the right edge instead.
        let change: Option<&Change> = (!entry.dir)
            .then(|| self.marks.files.get(&entry.path))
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
                base.patch(theme.fg(Token::Dim)),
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

        // Column `x + 4`: the name, cut on the right when it does not fit; the right gutter and the git letter keep the
        // last two columns.
        let name_x = x.saturating_add(NAME_OFFSET);
        let name_off = usize::from(name_x.saturating_sub(area.x));
        let right: Option<(&str, Token)> = if entry.dir {
            self.marks.dirs.contains(&entry.path).then_some(("●", Token::Dim))
        } else {
            change.map(|change| (git_letter(change.kind), mark_token(change.kind)))
        };
        let room = usize::from(area.width).saturating_sub(name_off).saturating_sub(2);
        let name = fit_right(&clean(&entry.name), room);
        let name_style = base.patch(theme.fg(Token::Text));
        buf.set_stringn(name_x, area.y, &name, room, name_style);

        if let Some((letter, token)) = right {
            let x = area.right().saturating_sub(1);
            buf.set_stringn(x, area.y, letter, 1, base.patch(theme.fg(token)));
        }
    }
}

/// The scrollbar column of a windowed list: `ScrollbarTrack` for the track, `ScrollbarThumb` for the thumb.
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
        buf.set_stringn(
            x,
            area.y + u16::try_from(row).unwrap_or(0),
            glyph,
            1,
            theme.fg(token).bg(Color::Reset),
        );
    }
}

/// The marks of the shown folder and its open folders, from the change list: the changed files and the folders
/// holding a change below them, both by absolute path.
#[derive(Debug, Default)]
pub(crate) struct Marks {
    /// Changed file (absolute path) → its index in the change list.
    pub(crate) files: HashMap<PathBuf, usize>,
    /// Folders holding a changed path below them (absolute path).
    pub(crate) dirs: HashSet<PathBuf>,
}

/// Adds the ancestor folders of `target` between `shown` and the file itself to `marks.dirs`.
fn mark_ancestors(marks: &mut Marks, shown: &Path, target: &Path) {
    let inside = |dir: &Path| dir != shown && dir.starts_with(shown);
    let mut folder = target.parent().filter(|dir| inside(dir));
    while let Some(dir) = folder {
        marks.dirs.insert(dir.to_path_buf());
        folder = dir.parent().filter(|parent| inside(parent));
    }
}

impl FilesView {
    /// The marks of the shown folder, from the change list: one pass over the changes, comparing absolute paths, so
    /// marking a folder of ten thousand entries costs the change list and never the rows, and two files with the
    /// same name at different depths are never confused.
    pub(crate) fn rebuild_marks(&mut self) {
        let mut marks = Marks::default();
        for (index, change) in self.changes.iter().enumerate() {
            let target = self.root.join(Path::new(&change.path));
            if !target.starts_with(&self.dir) {
                continue;
            }
            marks.files.insert(target.clone(), index);
            mark_ancestors(&mut marks, &self.dir, &target);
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

        /// A Files name, notice, status or snippet cut on the right fits its room, for any text.
        #[test]
        fn fit_right_fits_the_room(text in hostile_text(), max in 0usize..60) {
            prop_assert!(UnicodeWidthStr::width(fit_right(&text, max).as_str()) <= max);
        }

    }
}

#[cfg(test)]
mod look {
    use std::path::Path;
    use std::time::Instant;

    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::Color;

    use super::*;
    use crate::panel::changes_local::EditBaselines;
    use crate::panel::files::icons::Kind;
    use crate::panel::files::walk::{Entry, Listing, Sort};
    use crate::panel::side::RenderCtx;
    use crate::panel::side::files::Mode;
    use crate::prompt_frame::icons::IconMode;
    use crate::theme::Theme;

    fn file(dir: &Path, name: &str, kind: Kind) -> Entry {
        Entry {
            name: name.to_owned(),
            path: dir.join(name),
            dir: false,
            size: 1,
            mtime: None,
            depth: 0,
            kind,
        }
    }

    fn folder(dir: &Path, name: &str) -> Entry {
        Entry {
            name: name.to_owned(),
            path: dir.join(name),
            dir: true,
            size: 0,
            mtime: None,
            depth: 0,
            kind: Kind::Folder,
        }
    }

    fn view_with(dir: &Path, entries: Vec<Entry>, changes: Vec<Change>) -> FilesView {
        let mut view = FilesView::local(dir.to_path_buf(), EditBaselines::default());
        view.set_icon_mode(IconMode::Nerd);
        view.root = dir.to_path_buf();
        view.dir = dir.to_path_buf();
        view.listing = Listing::new(entries, Sort::Name, false, dir.to_path_buf());
        view.set_changes(changes);
        view.selected = 0;
        view.scroll = 0;
        view.follow = false;
        view
    }

    fn ctx(theme: &Theme) -> RenderCtx<'_> {
        RenderCtx {
            theme,
            low_motion: true,
            now: Instant::now(),
            icons: IconMode::Nerd,
        }
    }

    fn render_list_at(view: &mut FilesView, width: u16, height: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        let theme = Theme::default();
        view.render_list(Rect::new(0, 0, width, height), &mut buf, &ctx(&theme));
        buf
    }

    fn render_hits_at(view: &mut FilesView, width: u16, height: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        let theme = Theme::default();
        view.render_hits(Rect::new(0, 0, width, height), &mut buf, &ctx(&theme));
        buf
    }

    fn row(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf.cell((x, y)).map_or(" ", |c| c.symbol()))
            .collect()
    }

    fn at(buf: &Buffer, x: u16, y: u16) -> String {
        buf.cell((x, y)).map_or(" ".to_owned(), |c| c.symbol().to_owned())
    }

    #[test]
    fn unselected_tree_names_use_the_text_style() {
        let dir = tempfile::tempdir().expect("tempdir");
        let entries = vec![
            folder(dir.path(), "src"),
            file(dir.path(), "main.rs", Kind::Rust),
            file(dir.path(), "other.txt", Kind::Plain),
        ];
        let mut view = view_with(dir.path(), entries, vec![]);
        view.selected = 2;
        let buf = render_list_at(&mut view, 40, 4);
        let theme = Theme::default();
        for y in [0, 1] {
            let cell = buf.cell((4, y)).expect("name cell");
            assert_eq!(
                cell.fg,
                theme.color(Token::Text),
                "row {y} name is normal text: {:?}",
                row(&buf, y)
            );
            assert_ne!(cell.fg, theme.color(Token::Dim), "row {y} name is not dim");
        }
    }

    #[test]
    fn a_long_tree_name_truncates_on_the_right() {
        let dir = tempfile::tempdir().expect("tempdir");
        let name = "a-very-long-file-name-that-does-not-fit-in-a-narrow-panel.rs";
        let mut view = view_with(dir.path(), vec![file(dir.path(), name, Kind::Rust)], vec![]);
        let buf = render_list_at(&mut view, 30, 3);
        let line = row(&buf, 0);
        let shown: String = line.chars().skip(4).collect();
        let shown = shown.trim_end();
        assert!(shown.starts_with("a-very-long"), "the name keeps its start: {shown:?}");
        assert!(shown.ends_with('…'), "the name ends with an ellipsis: {shown:?}");
    }

    #[test]
    fn contents_status_and_snippet_truncate_on_the_right() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut view = view_with(dir.path(), vec![], vec![]);
        view.mode = Mode::Contents;
        view.query = Edit::new("needle");
        view.hits = vec![search::Hit {
            path: "src/app/approval.rs".to_owned(),
            line: 118,
            text: "pub fn needs_approval(call: &ToolCall) -> bool {".to_owned(),
        }];
        view.hit_at = 0;
        view.hit_scroll = 0;
        let (running, _tx) = search::Running::stub(Some(312), false);
        view.live = Some(running);
        let buf = render_hits_at(&mut view, 40, 8);
        let status = row(&buf, 0);
        let status = status.trim();
        assert!(
            status.starts_with("⠋ searching "),
            "the status keeps its start: {status:?}"
        );
        assert!(status.ends_with('…'), "the status ends with an ellipsis: {status:?}");
        let snippet = row(&buf, 3);
        let snippet = snippet.trim();
        assert!(
            snippet.starts_with("pub fn needs_approval"),
            "the snippet keeps its start: {snippet:?}"
        );
        assert!(snippet.ends_with('…'), "the snippet ends with an ellipsis: {snippet:?}");
    }

    #[test]
    fn a_long_notice_truncates_on_the_right() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut view = view_with(dir.path(), vec![], vec![]);
        view.read_error = Some("permission denied: the folder cannot be read because of its owner and mode".to_owned());
        let buf = render_list_at(&mut view, 30, 3);
        let line = row(&buf, 1);
        let notice = line.trim();
        assert!(
            notice.starts_with("permission denied"),
            "the notice keeps its start: {notice:?}"
        );
        assert!(notice.ends_with('…'), "the notice ends with an ellipsis: {notice:?}");
    }

    #[test]
    fn a_one_cell_gutter_separates_names_from_the_git_letter_and_the_scrollbar() {
        let dir = tempfile::tempdir().expect("tempdir");
        let name = "a-very-long-file-name-that-does-not-fit-in-a-narrow-panel.rs";
        let mut entries = vec![file(dir.path(), name, Kind::Rust)];
        for i in 0..5 {
            entries.push(file(dir.path(), &format!("other{i}.txt"), Kind::Plain));
        }
        let mut view = view_with(
            dir.path(),
            entries,
            vec![Change {
                path: name.to_owned(),
                kind: ChangeKind::Modified,
                added: Some(1),
                removed: Some(1),
            }],
        );
        let fits = render_list_at(&mut view, 30, 6);
        assert_eq!(at(&fits, 29, 0), "M", "the git letter stays at the right edge");
        assert_eq!(at(&fits, 28, 0), " ", "one blank cell before the git letter");

        let scrolled = render_list_at(&mut view, 30, 3);
        assert_eq!(at(&scrolled, 27, 0), "M", "the git letter moves in before the gutter");
        assert_eq!(at(&scrolled, 26, 0), " ", "one blank cell before the git letter");
        assert_eq!(at(&scrolled, 28, 0), " ", "one blank cell before the scrollbar");
        assert!(
            matches!(at(&scrolled, 29, 0).as_str(), "█" | "░"),
            "the scrollbar stays at the right edge: {:?}",
            row(&scrolled, 0)
        );
        let theme = Theme::default();
        let bg = scrolled.cell((29, 0)).expect("scrollbar cell").bg;
        assert_ne!(
            bg,
            theme.color(Token::SelectedBg),
            "the scrollbar takes no selection background"
        );
        assert_eq!(bg, Color::Reset, "the scrollbar background is neutral");
    }

    #[test]
    fn a_contents_selection_paints_the_snippet_row_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut view = view_with(dir.path(), vec![], vec![]);
        view.mode = Mode::Contents;
        view.hits = vec![
            search::Hit {
                path: "src/a.rs".to_owned(),
                line: 3,
                text: "fn first() {}".to_owned(),
            },
            search::Hit {
                path: "src/b.rs".to_owned(),
                line: 9,
                text: "fn second() {}".to_owned(),
            },
        ];
        view.hit_at = 1;
        view.hit_scroll = 0;
        let buf = render_hits_at(&mut view, 40, 8);
        let theme = Theme::default();
        let selected = theme.color(Token::SelectedBg);
        // Hit 1 is drawn on rows 4 (its path:line) and 5 (its line); hit 0 on rows 2 and 3.
        for y in [4, 5] {
            assert_eq!(
                buf.cell((0, y)).expect("cell").bg,
                selected,
                "row {y} of the selected hit"
            );
        }
        for y in [2, 3] {
            assert_ne!(buf.cell((0, y)).expect("cell").bg, selected, "row {y} of another hit");
        }
    }

    #[test]
    fn a_new_file_wears_the_status_lines_signs() {
        assert_eq!(mark(ChangeKind::Added), "+");
        assert_eq!(mark(ChangeKind::Untracked), "+", "one sign for a new file everywhere");
        assert_eq!(mark(ChangeKind::Modified), "~");
        assert_eq!(mark(ChangeKind::Deleted), "-");
        assert_eq!(mark(ChangeKind::Renamed), ">");
        assert_eq!(mark(ChangeKind::Conflicted), "!");
    }

    #[test]
    fn a_long_contents_list_draws_a_scrollbar_beside_its_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut view = view_with(dir.path(), vec![], vec![]);
        view.mode = Mode::Contents;
        view.hits = (0..12)
            .map(|i| search::Hit {
                path: format!("src/h{i}.rs"),
                line: i + 1,
                text: format!("fn hit{i}() {{}}"),
            })
            .collect();
        view.hit_at = 0;
        view.hit_scroll = 0;
        // Eight rows: two status rows, then six list rows, three hits of two rows at a time.
        let buf = render_hits_at(&mut view, 40, 8);
        for y in 2..8 {
            assert!(
                matches!(at(&buf, 39, y).as_str(), "█" | "░"),
                "row {y} has the scrollbar: {:?}",
                row(&buf, y)
            );
            assert_eq!(
                at(&buf, 38, y),
                " ",
                "row {y} keeps a blank column before the scrollbar"
            );
        }
    }
}

#[cfg(test)]
mod field_keys {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::Edit;

    #[test]
    fn a_one_line_field_types_deletes_and_moves_and_leaves_other_keys() {
        let mut edit = Edit::default();
        let mut press = |code, modifiers, text: &str, at: usize| {
            let taken = edit.key(KeyEvent::new(code, modifiers));
            assert_eq!((edit.text.as_str(), edit.at), (text, at), "{code:?}");
            taken
        };
        let none = KeyModifiers::NONE;
        assert!(press(KeyCode::Char('a'), none, "a", 1));
        assert!(press(KeyCode::Char('B'), KeyModifiers::SHIFT, "aB", 2));
        assert!(press(KeyCode::Char('c'), none, "aBc", 3));
        assert!(press(KeyCode::Left, none, "aBc", 2));
        assert!(press(KeyCode::Backspace, none, "ac", 1));
        assert!(press(KeyCode::Delete, none, "a", 1));
        assert!(press(KeyCode::Home, none, "a", 0));
        assert!(press(KeyCode::Right, none, "a", 1));
        assert!(press(KeyCode::Home, none, "a", 0));
        assert!(press(KeyCode::End, none, "a", 1));
        assert!(!press(KeyCode::Char('x'), KeyModifiers::CONTROL, "a", 1));
        assert!(!press(KeyCode::F(5), none, "a", 1));
    }
}
