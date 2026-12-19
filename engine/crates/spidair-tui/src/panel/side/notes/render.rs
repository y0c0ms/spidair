//! What the Notes tab draws for a row: the one-cell state glyph, the title, the right column (age and count, or the
//! armed delete), the hint line, the age sections' labels, the `+` row and the empty line. Everything here is pixels;
//! the state lives in [`NotesView`](super::NotesView) (`panel/side/notes.rs`) and the keys beside it.
//!
//! The row is `bar · glyph · title … age count` on one line and `hint` under it, indented past the bar and the glyph.
//! The glyph comes from the app's [`IconMode`], so a terminal without the Nerd font draws a box, never letters.
//!
//! **The sections.** Unfiltered, the list is grouped by the age of the last write: `today` (the same local calendar
//! day), `this week` (up to seven days back) and `older`, each under one muted label. The label is a row of the list —
//! it scrolls with its notes and costs one row per non-empty group — but never a row the selection lands on: the
//! selection is an index into the notes, not into the drawn rows. A filter is one flat group with no labels: grouping
//! matching notes by age would say something about the note, not about the match.

use std::time::SystemTime;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use time::{OffsetDateTime, UtcOffset};

use super::{CONFIRM_HINT, EMPTY, HINT_INDENT, PLUS_ROW, Row};
use crate::panel::notes::store::{Note, age_label};
use crate::panel::side::RenderCtx;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::{Theme, Token};

/// How old a note's last write may be and still count as `this week`: seven days, to the second.
const WEEK: time::Duration = time::Duration::hours(24 * 7);

/// What a note's one-cell state glyph says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    /// At least one box is unchecked.
    Open,
    /// Every box is checked: the row recedes to dim.
    Complete,
    /// The note's title is open in the row (`r`).
    Editing,
    /// No task list: no count and no hint.
    Plain,
}

impl State {
    /// The state of `note`; `editing` wins over the rest (the operator is in its title).
    pub(super) fn of(note: &Note, editing: bool) -> Self {
        if editing {
            State::Editing
        } else if note.total == 0 {
            State::Plain
        } else if note.done >= note.total {
            State::Complete
        } else {
            State::Open
        }
    }

    /// The glyph of `state` in `mode`, one cell wide.
    pub(super) fn glyph(self, mode: IconMode) -> &'static str {
        let glyphs = crate::prompt_frame::icons::glyphs(mode);
        match (self, mode) {
            (State::Open, IconMode::Nerd) => "\u{F0131}", // nf-md-checkbox_blank_outline
            (State::Complete, IconMode::Nerd) => "\u{F0135}", // nf-md-checkbox_marked_outline
            (State::Editing, IconMode::Nerd) => "\u{F03EB}", // nf-md-pencil
            (State::Plain, IconMode::Nerd) => "\u{F11D7}", // nf-md-note_text_outline
            (State::Open, _) => glyphs.box_open,
            (State::Complete, _) => glyphs.box_done,
            (State::Editing, _) => glyphs.editing,
            (State::Plain, _) => glyphs.dot,
        }
    }

    /// The theme token the glyph is drawn with: the open box muted, a done one dim, the pencil the accent.
    pub(super) fn token(self) -> Token {
        match self {
            State::Open => Token::Muted,
            State::Complete | State::Plain => Token::Dim,
            State::Editing => Token::Accent,
        }
    }
}

/// What the caller painted under a row, and what the row is: the selection background, the note whose title is open
/// in the row (`r`), and what its right column shows.
#[derive(Debug, Clone, Copy)]
pub(super) struct Paint {
    /// The style every span goes on top of (the selection's background, or none).
    pub(super) base: Style,
    /// This row is the selected note's.
    pub(super) selected: bool,
    /// The note's title is open in the row.
    pub(super) editing: bool,
    /// What the row's right column shows.
    pub(super) right: Right,
}

/// What a row's right column says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Right {
    /// The age of the last write, and the `done/total` count when the list is wide enough for it.
    Age {
        /// The list has room for the count and the note has a list to count.
        count: bool,
    },
    /// `d again`, in warning, while `d` has armed the delete.
    Confirm,
}

/// Draws a note's title row: the accent bar on the selected row, the one-cell state glyph, the title (bold, dim once
/// every box is checked), and the age with the checked/total count at the right — or `d again` while `d` is armed.
pub(super) fn draw_note(rect: Rect, note: &Note, paint: Paint, buf: &mut Buffer, theme: &Theme, icons: IconMode) {
    let state = State::of(note, paint.editing);
    let x = draw_gutter(rect, state, paint, buf, theme, icons);
    let (right, right_token) = right_label(note, paint.right);
    let right_w = u16::try_from(text::width(&right)).unwrap_or(u16::MAX);
    let title_room = rect.right().saturating_sub(x).saturating_sub(right_w.saturating_add(1));
    if title_room > 0 {
        let complete = state == State::Complete;
        let token = if complete { Token::Dim } else { Token::Text };
        let mut style = paint.base.patch(theme.fg(token));
        if !complete {
            style = style.add_modifier(Modifier::BOLD);
        }
        let line = text::truncate(&Line::styled(note.title.clone(), style), usize::from(title_room), "…");
        buf.set_line(x, rect.y, &line, title_room);
    }
    if right_w > 0 && right_w <= rect.width {
        buf.set_stringn(
            rect.right().saturating_sub(right_w),
            rect.y,
            &right,
            usize::from(right_w),
            paint.base.patch(theme.fg(right_token)),
        );
    }
}

/// Draws a row's first three cells — the accent bar (blank on every other row, so the glyph column never moves), the
/// state glyph and the space after it — and returns the column the title starts at.
fn draw_gutter(rect: Rect, state: State, paint: Paint, buf: &mut Buffer, theme: &Theme, icons: IconMode) -> u16 {
    if rect.width == 0 {
        return rect.x;
    }
    if paint.selected {
        buf.set_stringn(rect.x, rect.y, "▎", 1, paint.base.patch(theme.fg(Token::Accent)));
    } else {
        buf.set_stringn(rect.x, rect.y, " ", 1, paint.base);
    }
    let mut x = rect.x.saturating_add(1);
    if x < rect.right() {
        let style = paint.base.patch(theme.fg(state.token()));
        buf.set_stringn(x, rect.y, state.glyph(icons), 1, style);
        x = x.saturating_add(1);
    }
    if x < rect.right() {
        buf.set_stringn(x, rect.y, " ", 1, paint.base);
        x = x.saturating_add(1);
    }
    x
}

/// What a row's right column says and the token it is drawn with: the age and `done/total` (the count only when the
/// list is wide and the note has a list), or `d again` in warning while the delete is armed.
fn right_label(note: &Note, right: Right) -> (String, Token) {
    let age = age_label(note.age);
    match right {
        Right::Confirm => (CONFIRM_HINT.to_owned(), Token::Warning),
        Right::Age { count: true } => (format!("{age} {}/{}", note.done, note.total), Token::Dim),
        Right::Age { count: false } => (age, Token::Dim),
    }
}

/// Draws a note's hint row: the first open item, dim, indented under the title.
pub(super) fn draw_hint(rect: Rect, note: &Note, base: Style, buf: &mut Buffer, theme: &Theme) {
    let Some(hint) = note.hint.as_deref() else {
        return;
    };
    let line = Line::styled(format!("{HINT_INDENT}{hint}"), base.patch(theme.fg(Token::Dim)));
    let cut = text::truncate(&line, usize::from(rect.width), "…");
    buf.set_line(rect.x, rect.y, &cut, rect.width);
}

/// Draws the empty state: the one inviting line under the `+` row.
pub(super) fn render_empty(area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let dim = cx.theme.fg(Token::Dim);
    let y = area.y.saturating_add(1);
    if y >= area.bottom() {
        return;
    }
    let line = Line::styled(EMPTY, dim);
    for (y, wrapped) in (y..area.bottom()).zip(text::wrap(&line, usize::from(area.width))) {
        buf.set_line(area.x, y, &wrapped, area.width);
    }
}

/// How long ago a note was written, as the list shows it: `now`, `3m`, `2h`, `4d`.
/// Draws the `+` row: the accent label, and while it has the focus the selection background and the accent bar, so the
/// keyboard route to a new note looks like the selected note's row.
pub(super) fn draw_plus(rect: Rect, focused: bool, buf: &mut Buffer, theme: &Theme) {
    if !focused {
        let line = Line::styled(PLUS_ROW, theme.fg(Token::Accent));
        let cut = text::truncate(&line, usize::from(rect.width), "…");
        buf.set_line(rect.x, rect.y, &cut, rect.width);
        return;
    }
    buf.set_style(rect, theme.bg(Token::SelectedBg));
    if rect.width == 0 {
        return;
    }
    buf.set_stringn(rect.x, rect.y, "▎", 1, theme.fg(Token::Accent));
    let x = rect.x.saturating_add(1);
    let room = rect.width.saturating_sub(1);
    let line = Line::styled(PLUS_ROW, theme.fg(Token::Accent).add_modifier(Modifier::BOLD));
    let cut = text::truncate(&line, usize::from(room), "…");
    buf.set_line(x, rect.y, &cut, room);
}

/// The age sections the list draws its notes under, in the order it draws them: the age column, promoted to a
/// header. A section with no note is not drawn at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Section {
    /// Written on the current local calendar day.
    Today,
    /// Written before today, but no more than [`WEEK`] ago.
    Week,
    /// Written more than [`WEEK`] ago.
    Older,
}

impl Section {
    /// The sections, in the order the list draws them.
    pub(super) const ALL: [Section; 3] = [Section::Today, Section::Week, Section::Older];

    /// The muted label drawn over the section's notes.
    pub(super) fn label(self) -> &'static str {
        match self {
            Section::Today => "today",
            Section::Week => "this week",
            Section::Older => "older",
        }
    }

    /// The section `modified` falls in at `now`, in the calendar of `offset`: the same local day is today, up to
    /// [`WEEK`] old is this week, and beyond is older. The day boundary is the local calendar's, so a note written at
    /// 23:59 yesterday is this week at 00:30, not today, even though it is only minutes old.
    pub(super) fn of(modified: SystemTime, now: SystemTime, offset: UtcOffset) -> Self {
        let modified = OffsetDateTime::from(modified).to_offset(offset);
        let now = OffsetDateTime::from(now).to_offset(offset);
        if modified.date() == now.date() {
            Section::Today
        } else if now - modified <= WEEK {
            Section::Week
        } else {
            Section::Older
        }
    }

    /// This section's place in [`Section::ALL`].
    fn index(self) -> usize {
        match self {
            Section::Today => 0,
            Section::Week => 1,
            Section::Older => 2,
        }
    }
}

/// The machine's UTC offset at `now`; UTC when the platform will not say (the sections then cut at UTC midnight).
pub(super) fn local_offset(now: SystemTime) -> UtcOffset {
    UtcOffset::local_offset_at(OffsetDateTime::from(now)).unwrap_or(UtcOffset::UTC)
}

/// Draws a section's label: muted, at the list's left edge, over its notes. It is a label, never a row the selection
/// lands on.
pub(super) fn draw_section(rect: Rect, section: Section, buf: &mut Buffer, theme: &Theme) {
    let line = Line::styled(section.label(), theme.fg(Token::Muted));
    let cut = text::truncate(&line, usize::from(rect.width), "…");
    buf.set_line(rect.x, rect.y, &cut, rect.width);
}

/// The flat rows of `visible`, top to bottom: when `grouped`, each non-empty age section (its label, then its notes),
/// else the notes alone; one state row per note and — when the list is wide enough — its hint row under it, so the
/// mouse and the scroll map a screen row to a note the same way at either width. Grouping keeps the store's order
/// inside a section (newest first), and every today note is newer than every week one, so the sections need no sort.
pub(super) fn note_rows(
    visible: &[usize],
    notes: &[Note],
    wide: bool,
    grouped: bool,
    now: SystemTime,
    offset: UtcOffset,
) -> Vec<Row> {
    let mut buckets: [Vec<usize>; 3] = std::array::from_fn(|_| Vec::new());
    if grouped {
        for index in visible {
            buckets[Section::of(notes[*index].modified, now, offset).index()].push(*index);
        }
    } else {
        buckets[0].extend_from_slice(visible);
    }
    let per_note = if wide { 2 } else { 1 };
    let mut rows = Vec::with_capacity(visible.len() * per_note + Section::ALL.len());
    for (at, bucket) in buckets.into_iter().enumerate() {
        if bucket.is_empty() {
            continue;
        }
        if grouped {
            rows.push(Row::Header(Section::ALL[at]));
        }
        for index in bucket {
            rows.push(Row::Note {
                note: index,
                hint: false,
            });
            if wide {
                rows.push(Row::Note {
                    note: index,
                    hint: true,
                });
            }
        }
    }
    rows
}
