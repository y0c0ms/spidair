//! The header row of the side panel: on the left the current view's icon, name and meta, then the icon strip of every
//! view, and at the right edge the collapse button (`»`, see [`icons::collapse_glyph`]): ` glyph ` with a space on
//! each side. The button is always drawn and [`draw`] returns its hit rectangle; the strip's slots give way before it
//! does.
//!
//! Each strip slot is `pad · glyph · badge` (the glyph is [`icons::cell_width`] wide): the selected slot is a filled
//! chip (the theme's selected background, no bar, no outline) and its glyph is the brighter text colour, the others
//! are dim. A loading view's slot gets a shimmering underline, a dot badge pulses (see [`motion::pulse_bright`]), a
//! count shows its number (`+` from ten up). The left part gives way first: the meta keeps whole words only (a tag is
//! dropped rather than cut), then the name is cut with an ellipsis; the strip keeps its slots as long as [`MIN_LEFT`]
//! columns remain for the left part, and counts the rest below. A trailing zoom level (`100%`) in the meta is kept
//! before the other text: when the whole meta does not fit, the `alt+N` number is skipped, the name is cut and the
//! other meta dropped so the level stays on screen.
//!
//! Nothing is dropped in silence: when the tabs do not all fit, the last drawn slot becomes a dim `+N` (`+4` for ten
//! views in six slots) — same width, and not a click target. And while the column has the keys the left part prefixes
//! the current tab's `alt+N` number (`1·A Agents`), which is the only place the strip and the foot hint's `alt+1-9`
//! meet; the number is skipped rather than cutting the name.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::Badge;
use super::icons::{self, ViewIcon};
use crate::panel::motion;
use crate::prompt_frame::icons::IconMode;
use crate::text::slice_or_empty;
use crate::theme::{Theme, Token};

/// Columns the left part keeps before the strip gives up slots.
pub(super) const MIN_LEFT: u16 = 8;

/// Columns the left part (the current view's name and meta) keeps before the strip takes names: the names are extra, the
/// name and meta of the view on show come first.
const LABEL_LEFT: u16 = 24;

/// One view as the strip shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Slot {
    /// The view's icon.
    pub(super) icon: ViewIcon,
    /// The badge to show (already filtered: a dot only while unseen, a count only when non-zero), [`Badge::None`]
    /// when nothing shows.
    pub(super) badge: Badge,
    /// The view is loading: its slot gets the shimmer.
    pub(super) loading: bool,
}

/// What the header shows.
#[derive(Debug, Clone, Copy)]
pub(super) struct Header<'a> {
    /// The current view's name.
    pub(super) title: &'a str,
    /// The current view's meta (may be empty).
    pub(super) meta: &'a str,
    /// The current view's icon.
    pub(super) icon: ViewIcon,
    /// Every view, in order.
    pub(super) slots: &'a [Slot],
    /// Index of the current view in `slots`.
    pub(super) selected: usize,
    /// The column has the keys: the left part prefixes the current tab's `alt+N` number (`1·A Agents`), so the strip's
    /// unnumbered icons and the foot hint's `alt+1-9` meet somewhere.
    pub(super) keys: bool,
    /// Every view's name, in order, for the labelled strip (see [`plan`]). Empty when the names are not given: the strip
    /// is then icons only.
    pub(super) names: &'a [String],
}

/// The animation clock: `ms` since the panel was made, and whether animations are off.
#[derive(Debug, Clone, Copy)]
pub(super) struct Clock {
    /// Milliseconds since the panel was made.
    pub(super) ms: u64,
    /// Low motion: the pulse and the shimmer are drawn still.
    pub(super) low_motion: bool,
}

/// How the header looks: the icon mode, the clock and the theme.
#[derive(Debug, Clone, Copy)]
pub(super) struct Look<'a> {
    /// Which glyph set draws the icons.
    pub(super) mode: IconMode,
    /// The animation clock.
    pub(super) clock: Clock,
    /// The colours.
    pub(super) theme: &'a Theme,
}

/// Columns of one strip slot in `mode`.
pub(super) fn slot_width(mode: IconMode) -> u16 {
    icons::cell_width(mode) + 2
}

/// Columns of the collapse button in `mode`: the glyph with a space on each side.
pub(super) fn button_cols(mode: IconMode) -> u16 {
    icons::button_width(mode) + 2
}

/// How many of `count` slots fit in `width` columns beside the left part and the collapse button.
pub(super) fn slots_that_fit(count: usize, width: u16, mode: IconMode) -> usize {
    let sw = slot_width(mode);
    let room = width.saturating_sub(2 + MIN_LEFT + button_cols(mode)) / sw;
    count.min(usize::from(room))
}

/// What [`draw`] drew: where to click.
#[derive(Debug, Clone, Default)]
pub(super) struct Hits {
    /// The rectangle of each drawn cell, with the view a click on it selects: a tab, or a `+N` count (which selects the
    /// nearest view it hides).
    pub(super) slots: Vec<(usize, Rect)>,
    /// The collapse button (empty when the area is empty).
    pub(super) button: Rect,
}

/// One cell of the strip, left to right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    /// The view the cell shows, or for a count the nearest view it hides: what a click selects.
    index: usize,
    /// Columns the cell takes.
    width: u16,
    /// `Some(n)` for a count of `n` views the strip hides (a dim `+n`, not a tab); `None` for a tab.
    hidden: Option<usize>,
    /// The tab shows its name after the icon.
    named: bool,
}

/// Columns of a labelled tab: `pad · glyph · space · name · space · badge · pad` in nerd, and without the glyph in
/// unicode and ascii, where the name is the tab (`pad · name · space · badge · pad`).
fn label_width(name: &str, mode: IconMode) -> u16 {
    let name = u16::try_from(name.width()).unwrap_or(u16::MAX);
    if mode == IconMode::Nerd {
        name.saturating_add(icons::cell_width(mode) + 5)
    } else {
        name.saturating_add(4)
    }
}

/// The cells of the strip at `width`, left to right. The names come with the icons when every view's name fits beside
/// the left part ([`Header::names`]). Otherwise the strip shows the icons, and the views it cannot hold are counts: the
/// tabs run from the first view unless the current one would be cut off (see [`window`]).
fn plan(header: &Header<'_>, width: u16, mode: IconMode) -> Vec<Cell> {
    let len = header.slots.len();
    if len > 0 && header.names.len() == len {
        let cells: Vec<Cell> = header
            .names
            .iter()
            .enumerate()
            .map(|(index, name)| Cell {
                index,
                width: label_width(name, mode),
                hidden: None,
                named: true,
            })
            .collect();
        let total: u32 = cells.iter().map(|c| u32::from(c.width)).sum();
        if total + u32::from(LABEL_LEFT) <= u32::from(strip_room(width, mode)) {
            return cells;
        }
    }
    let fit = slots_that_fit(len, width, mode);
    if fit == 0 {
        return Vec::new();
    }
    let sw = slot_width(mode);
    let (start, end) = window(len, header.selected, fit);
    let icon_cell = |index| Cell {
        index,
        width: sw,
        hidden: None,
        named: false,
    };
    let mut cells = Vec::with_capacity(fit);
    // Two cells with views on both sides of the current one: it takes one, and one count stands for all the others.
    let alone = end - start == 1 && start > 0 && end < len && fit == 2;
    if start > 0 {
        cells.push(Cell {
            index: start - 1,
            width: sw,
            hidden: Some(if alone { len - 1 } else { start }),
            named: false,
        });
    }
    cells.extend((start..end).map(icon_cell));
    if end < len && !alone {
        cells.push(Cell {
            index: end,
            width: sw,
            hidden: Some(len - end),
            named: false,
        });
    }
    cells
}

/// The tabs `start..end` the icon strip shows in `fit` cells (at least one). The strip starts at the first
/// view while the current one fits beside the trailing count; past that it ends at the current view, so the view a key
/// or a click made current is on the strip.
fn window(len: usize, selected: usize, fit: usize) -> (usize, usize) {
    if len <= fit {
        return (0, len);
    }
    if fit < 2 {
        return (0, 0);
    }
    if selected < fit - 1 {
        return (0, fit - 1);
    }
    let end = selected + 1;
    let tabs = if end < len { (fit - 2).max(1) } else { fit - 1 };
    (end - tabs, end)
}

/// Columns the strip may take at `width`: what is left beside the left part and the collapse button.
fn strip_room(width: u16, mode: IconMode) -> u16 {
    width.saturating_sub(2 + MIN_LEFT + button_cols(mode))
}

/// Draws the header into the one-row `area` and returns the hit rectangles.
pub(super) fn draw(area: Rect, buf: &mut Buffer, header: &Header<'_>, look: Look<'_>) -> Hits {
    if area.width == 0 || area.height == 0 {
        return Hits::default();
    }
    let cells = plan(header, area.width, look.mode);
    let strip_w: u16 = cells.iter().map(|c| c.width).sum();
    let btn_w = button_cols(look.mode).min(area.width);
    let button = Rect::new(area.right() - btn_w, area.y, btn_w, 1);
    let glyph = icons::collapse_glyph(look.mode);
    buf.set_stringn(
        button.x + 1,
        button.y,
        glyph,
        usize::from(btn_w.saturating_sub(1)),
        look.theme.fg(Token::Dim),
    );
    let strip_x = button.x.saturating_sub(strip_w);
    let slots = strip(buf, area.y, strip_x, header, &cells, look);
    left(area, strip_x, header, look, buf);
    Hits { slots, button }
}

/// Columns the current tab's number takes (`1·`).
const NUM_COLS: u16 = 2;

/// Splits a trailing zoom level (`100%`) from the rest of the meta: `1/2 · 100%` is `("1/2", Some("100%"))`.
fn split_zoom(meta: &str) -> (&str, Option<&str>) {
    let Some((rest, last)) = meta.rsplit_once(" · ") else {
        return if is_zoom(meta) { ("", Some(meta)) } else { (meta, None) };
    };
    if is_zoom(last) {
        (rest, Some(last))
    } else {
        (meta, None)
    }
}

/// Whether `tag` is a zoom level: digits followed by `%`.
fn is_zoom(tag: &str) -> bool {
    tag.len() >= 2 && tag.ends_with('%') && tag.as_bytes()[..tag.len() - 1].iter().all(u8::is_ascii_digit)
}

/// The left part: the tab's number (while the column has the keys), the icon, the name and the meta, cut to the columns
/// before the strip. When the meta ends in a zoom level and the whole meta does not fit, the level is kept: the number
/// is skipped and the name is shortened with an ellipsis before the level is dropped.
fn left(area: Rect, strip_x: u16, header: &Header<'_>, look: Look<'_>, buf: &mut Buffer) {
    let (mode, theme) = (look.mode, look.theme);
    let x0 = area.x + 1;
    let avail = usize::from(strip_x.saturating_sub(x0 + 1));
    let cw = icons::cell_width(mode);
    let glyph = icons::glyph(header.icon, mode);
    let text = theme.fg(Token::Text);
    let mut x = x0;
    let icon_cols = usize::from(cw) + 1;
    let (_, zoom) = split_zoom(header.meta);
    let full_meta_fits =
        header.meta.is_empty() || header.title.width() + 2 + header.meta.width() <= avail.saturating_sub(icon_cols);
    let keep_zoom = zoom.is_some() && !full_meta_fits;
    // The number is worth the columns only while the name still fits whole: the name says which tab this is, the
    // number is a nicety, so a column too narrow for both keeps the name. Only the first nine tabs have an `alt+N` key,
    // so a later tab shows no number. While a zoom level is kept, the number also gives way to it.
    let numbered = !keep_zoom
        && header.keys
        && header.selected < 9
        && avail >= icon_cols + usize::from(NUM_COLS) + header.title.width()
        && (zoom.is_none()
            || header.title.width() + 2 + header.meta.width()
                <= avail.saturating_sub(icon_cols + usize::from(NUM_COLS)));
    let number = if numbered {
        let n = format!("{}·", header.selected.saturating_add(1));
        buf.set_stringn(x, area.y, &n, usize::from(NUM_COLS), theme.fg(Token::Dim));
        x += NUM_COLS;
        usize::from(NUM_COLS)
    } else {
        0
    };
    if avail <= icon_cols + number {
        return;
    }
    buf.set_stringn(x, area.y, glyph, usize::from(cw), text);
    x += cw + 1;
    let room = avail - icon_cols - number;
    let title = if header.keys { theme.fg(Token::Accent) } else { text };
    if let Some(zoom) = zoom.filter(|_| keep_zoom) {
        let zoom_w = zoom.width();
        let sep = if room > zoom_w + 1 {
            2
        } else {
            usize::from(room > zoom_w)
        };
        let title_room = room.saturating_sub(sep + zoom_w);
        let name = fit(header.title, title_room);
        buf.set_stringn(x, area.y, &name, title_room, title.add_modifier(Modifier::BOLD));
        let used = name.width();
        let after = if used > 0 { sep } else { 0 };
        let zoom_x = x.saturating_add(u16::try_from(used + after).unwrap_or(u16::MAX));
        let zoom_room = room.saturating_sub(used + after);
        buf.set_stringn(zoom_x, area.y, zoom, zoom_room, theme.fg(Token::Dim));
        return;
    }
    let name = fit(header.title, room);
    buf.set_stringn(x, area.y, &name, room, title.add_modifier(Modifier::BOLD));
    let used = name.width();
    x += u16::try_from(used).unwrap_or(0);
    let room = room.saturating_sub(used);
    if !header.meta.is_empty() && room > 4 {
        let meta = fit_whole_tags(header.meta, room - 2);
        if !meta.is_empty() {
            let s = format!("  {meta}");
            buf.set_stringn(x, area.y, &s, room, theme.fg(Token::Dim));
        }
    }
}

/// The strip's cells from `strip_x` on: a tab draws its icon (the selected one on a chip, in the text colour; the others
/// dim) and its name when the cell is labelled; a count draws `+N`. Returns each cell's rectangle with the view a click
/// on it selects.
fn strip(
    buf: &mut Buffer,
    y: u16,
    strip_x: u16,
    header: &Header<'_>,
    cells: &[Cell],
    look: Look<'_>,
) -> Vec<(usize, Rect)> {
    let mut x = strip_x;
    let mut hits = Vec::with_capacity(cells.len());
    for cell in cells {
        let rect = Rect::new(x, y, cell.width, 1);
        match cell.hidden {
            Some(count) => count_cell(buf, rect, count, look.theme),
            None => tab(buf, rect, header, *cell, look),
        }
        hits.push((cell.index, rect));
        x += cell.width;
    }
    hits
}

/// One tab's cell: the selected one on the chip, the icon at the pad, the name after it when labelled, the badge at the
/// cell's right and the loading underline under the whole cell.
fn tab(buf: &mut Buffer, rect: Rect, header: &Header<'_>, cell: Cell, look: Look<'_>) {
    let (mode, theme) = (look.mode, look.theme);
    let cw = icons::cell_width(mode);
    let slot = header.slots[cell.index];
    let selected = cell.index == header.selected;
    if selected {
        buf.set_style(rect, theme.bg(Token::SelectedBg));
    }
    let fg = if selected {
        theme.fg(Token::Text)
    } else {
        theme.fg(Token::Dim)
    };
    // A labelled tab in unicode or ascii is its name alone: the glyph there is the initial, which only the narrow strip
    // shows.
    let name_only = cell.named && mode != IconMode::Nerd;
    if !name_only {
        buf.set_stringn(rect.x + 1, rect.y, icons::glyph(slot.icon, mode), usize::from(cw), fg);
    }
    let badge_x = if cell.named {
        let (x, room) = if name_only {
            (rect.x + 1, usize::from(rect.width.saturating_sub(3)))
        } else {
            (rect.x + cw + 2, usize::from(rect.width))
        };
        buf.set_stringn(x, rect.y, &header.names[cell.index], room, fg);
        rect.right() - 2
    } else {
        rect.right() - 1
    };
    if slot.loading {
        shimmer_underline(buf, rect.x, rect.y, rect.width, look.clock, theme);
    }
    badge(buf, Rect::new(badge_x, rect.y, 1, 1), slot.badge, look);
}

/// A count of the views the strip hides: a dim `+N` (`+` from ten up), after the pad.
fn count_cell(buf: &mut Buffer, rect: Rect, count: usize, theme: &Theme) {
    let label = if count < 10 {
        format!("+{count}")
    } else {
        "+".to_owned()
    };
    buf.set_stringn(
        rect.x + 1,
        rect.y,
        &label,
        usize::from(rect.width.saturating_sub(1)),
        theme.fg(Token::Dim),
    );
}

/// The underline of a loading slot: `width` cells, the bright part sweeps across them (low motion: all accent).
pub(super) fn shimmer_underline(buf: &mut Buffer, x: u16, y: u16, width: u16, clock: Clock, theme: &Theme) {
    let at = motion::shimmer_column(clock.ms, width, clock.low_motion);
    for dx in 0..width {
        let lit = at.is_none_or(|c| c.abs_diff(dx) <= 1);
        let color = if lit {
            theme.color(Token::Accent)
        } else {
            theme.color(Token::Dim)
        };
        buf[(x + dx, y)].set_style(Style::new().add_modifier(Modifier::UNDERLINED).underline_color(color));
    }
}

/// The badge in its cell: a soft pulsing dot, a red dot for an unseen failure, or the count (`+` from ten up).
pub(super) fn badge(buf: &mut Buffer, cell: Rect, badge: Badge, look: Look<'_>) {
    let (clock, theme) = (look.clock, look.theme);
    match badge {
        Badge::None | Badge::Count(0) => {}
        Badge::Alert => {
            buf.set_stringn(cell.x, cell.y, "•", 1, theme.fg(Token::Error));
        }
        Badge::Dot => {
            let mut style = theme.fg(Token::Warning);
            if !motion::pulse_bright(clock.ms, clock.low_motion) {
                style = style.add_modifier(Modifier::DIM);
            }
            buf.set_stringn(cell.x, cell.y, "•", 1, style);
        }
        Badge::Runs => {
            buf.set_stringn(cell.x, cell.y, "•", 1, theme.fg(Token::Success));
        }
        Badge::Count(n) => {
            let s = if n < 10 { n.to_string() } else { "+".to_string() };
            buf.set_stringn(cell.x, cell.y, &s, 1, theme.fg(Token::Accent));
        }
    }
}

/// The header meta cut to whole tags that fit in `cols` columns. A tag is a run of words; the driving marker starts a
/// new tag (`docs.rs ● driving` is two tags). A tag that does not fit whole is dropped, never cut, and so is every tag
/// after it. Empty when not even the first tag fits.
pub(super) fn fit_whole_tags(s: &str, cols: usize) -> String {
    if s.width() <= cols {
        return s.to_string();
    }
    let first_end = s.find(" ●").unwrap_or(s.len());
    if slice_or_empty(s, ..first_end).width() > cols {
        return String::new();
    }
    let mut keep = first_end;
    for (i, _) in s.match_indices(" ●") {
        if slice_or_empty(s, ..i).width() > cols {
            break;
        }
        keep = i;
    }
    slice_or_empty(s, ..keep).to_string()
}

/// `s` cut to `cols` columns, with a trailing `…` when it does not fit.
pub(super) fn fit(s: &str, cols: usize) -> String {
    if s.width() <= cols {
        return s.to_string();
    }
    if cols == 0 {
        return String::new();
    }
    format!("{}…", crate::text::prefix_within(s, cols - 1))
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;

    use super::*;

    /// The five test views of the strip: an agent count, a diagram with unseen content, a loading browser, files, todo.
    fn slots() -> Vec<Slot> {
        vec![
            Slot {
                icon: ViewIcon::Agents,
                badge: Badge::Count(2),
                loading: false,
            },
            Slot {
                icon: ViewIcon::Diagram,
                badge: Badge::Dot,
                loading: false,
            },
            Slot {
                icon: ViewIcon::Browser,
                badge: Badge::None,
                loading: true,
            },
            Slot {
                icon: ViewIcon::Files,
                badge: Badge::None,
                loading: false,
            },
            Slot {
                icon: ViewIcon::Todo,
                badge: Badge::None,
                loading: false,
            },
        ]
    }

    fn row(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect()
    }

    /// The header drawn at `width` columns with `mode`, `low_motion` and clock `ms`, the first view current.
    fn draw_at(
        width: u16,
        mode: IconMode,
        low_motion: bool,
        ms: u64,
        list: &[Slot],
        selected: usize,
    ) -> (Buffer, Hits) {
        let area = Rect::new(0, 0, width, 1);
        let mut buf = Buffer::empty(area);
        let header = Header {
            title: "Agents",
            meta: "2/3 running",
            icon: ViewIcon::Agents,
            slots: list,
            selected,
            keys: false,
            names: &[],
        };
        let theme = Theme::default();
        let look = Look {
            mode,
            clock: Clock { ms, low_motion },
            theme: &theme,
        };
        let hits = draw(area, &mut buf, &header, look);
        (buf, hits)
    }

    /// The header as the snapshot shows it: the row, then a line that marks the chip cells with `^`, then one that marks
    /// the underlined cells (a loading view's mark) with `_`.
    fn snapshot(width: u16, mode: IconMode) -> String {
        let theme = Theme::default();
        let (buf, _) = draw_at(width, mode, true, 0, &slots(), 0);
        let chip: String = (0..width)
            .map(|x| {
                if buf[(x, 0)].bg == theme.color(Token::SelectedBg) {
                    '^'
                } else {
                    ' '
                }
            })
            .collect();
        let underline: String = (0..width)
            .map(|x| {
                if buf[(x, 0)].modifier.contains(Modifier::UNDERLINED) {
                    '_'
                } else {
                    ' '
                }
            })
            .collect();
        format!("{}\n{}\n{}", row(&buf, 0), chip, underline)
    }

    #[test]
    fn header_snapshot_60_columns_nerd() {
        insta::assert_snapshot!("header_nerd_60", snapshot(60, IconMode::Nerd));
    }

    #[test]
    fn header_snapshot_36_columns_nerd() {
        insta::assert_snapshot!("header_nerd_36", snapshot(36, IconMode::Nerd));
    }

    #[test]
    fn header_snapshot_60_columns_unicode() {
        insta::assert_snapshot!("header_unicode_60", snapshot(60, IconMode::Unicode));
    }

    #[test]
    fn header_snapshot_36_columns_unicode() {
        insta::assert_snapshot!("header_unicode_36", snapshot(36, IconMode::Unicode));
    }

    #[test]
    fn header_snapshot_60_columns_ascii() {
        insta::assert_snapshot!("header_ascii_60", snapshot(60, IconMode::Ascii));
    }

    #[test]
    fn header_snapshot_36_columns_ascii() {
        insta::assert_snapshot!("header_ascii_36", snapshot(36, IconMode::Ascii));
    }

    #[test]
    fn header_strip_keeps_all_five_slots_at_36_and_60() {
        let (_, hits) = draw_at(60, IconMode::Nerd, true, 0, &slots(), 0);
        let (button, hits) = (hits.button, hits.slots);
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0], (0, Rect::new(42, 0, 3, 1)));
        assert_eq!(hits[4], (4, Rect::new(54, 0, 3, 1)));
        assert_eq!(button, Rect::new(57, 0, 3, 1), "the button is the last three columns");
        let (_, hits) = draw_at(36, IconMode::Nerd, true, 0, &slots(), 0);
        assert_eq!(
            hits.slots.len(),
            5,
            "five 3-cell slots fit beside the left part at 36 columns"
        );
        assert_eq!(hits.slots[0], (0, Rect::new(18, 0, 3, 1)));
    }

    #[test]
    fn narrow_header_drops_trailing_slots() {
        let many: Vec<Slot> = slots().into_iter().chain(slots()).collect();
        let (_, hits) = draw_at(36, IconMode::Nerd, true, 0, &many, 0);
        assert_eq!(
            hits.slots.len(),
            7,
            "(36 - 2 - 8 - 3) / 3 slots of room: six icons and the `+4` count for the rest"
        );
        assert_eq!(hits.button, Rect::new(33, 0, 3, 1), "the button stays while slots drop");
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("ab", 4), "ab");
        assert_eq!(fit("abc", 0), "");
    }

    /// Slots that do not fit are not dropped in silence: the last cell of the strip counts them (`+4` for ten views in
    /// six tabs), same width, and a click on it selects the nearest view it hides.
    #[test]
    fn slots_that_do_not_fit_show_as_a_dim_count() {
        let theme = Theme::default();
        let many: Vec<Slot> = slots().into_iter().chain(slots()).collect();
        let (buf, hits) = draw_at(36, IconMode::Nerd, true, 0, &many, 0);
        let cells: Vec<String> = (0..36).map(|x| buf[(x, 0)].symbol().to_owned()).collect();
        let at = u16::try_from(cells.iter().position(|c| c == "+").expect("the count is drawn")).unwrap_or(0);
        assert_eq!(buf[(at, 0)].symbol(), "+");
        assert_eq!(buf[(at + 1, 0)].symbol(), "4", "ten views in seven cells hide four");
        assert_eq!(buf[(at, 0)].fg, theme.color(Token::Dim), "dim, not a badge");
        let count = hits.slots.last().copied().expect("the count is the last cell");
        assert_eq!(count.0, 6, "a click selects the first view the strip hides");
        assert!(
            count.1.contains(ratatui::layout::Position::new(at, 0)),
            "the count is the hit"
        );
        // Everything fits at 60 columns: no count.
        let (buf, hits) = draw_at(60, IconMode::Nerd, true, 0, &slots(), 0);
        assert!(!row(&buf, 0).contains('+'), "{:?}", row(&buf, 0));
        assert_eq!(hits.slots.len(), 5);
    }

    /// The current tab shows its `alt+N` number in the left part while the column has the keys, and only then.
    #[test]
    fn the_current_tab_shows_its_number_while_the_column_has_the_keys() {
        let theme = Theme::default();
        let line = |keys: bool| {
            let area = Rect::new(0, 0, 60, 1);
            let mut buf = Buffer::empty(area);
            let list = slots();
            let header = Header {
                title: "Diagrams",
                meta: "",
                icon: ViewIcon::Diagram,
                slots: &list,
                selected: 1,
                keys,
                names: &[],
            };
            let look = Look {
                mode: IconMode::Nerd,
                clock: Clock {
                    ms: 0,
                    low_motion: true,
                },
                theme: &theme,
            };
            draw(area, &mut buf, &header, look);
            row(&buf, 0)
        };
        let glyph = icons::glyph(ViewIcon::Diagram, IconMode::Nerd);
        let (plain, numbered) = (line(false), line(true));
        assert!(plain.trim_start().starts_with(&format!("{glyph} Di")), "{plain:?}");
        assert!(
            numbered.trim_start().starts_with(&format!("2·{glyph} Diagrams")),
            "{numbered:?}"
        );
        assert!(!plain.starts_with('2'), "no number without the keys: {plain:?}");
    }

    #[test]
    fn selected_icon_is_on_a_filled_chip_and_brighter() {
        let theme = Theme::default();
        let mut list = slots();
        list[0].badge = Badge::None;
        let (buf, _) = draw_at(60, IconMode::Nerd, true, 0, &list, 1);
        // Slot 1 starts at column 45 (60 - 3 - 5*3 + 3); its pad, glyph and badge cells share the chip.
        for x in 45..48 {
            assert_eq!(buf[(x, 0)].bg, theme.color(Token::SelectedBg), "chip cell {x}");
        }
        assert_eq!(buf[(45, 0)].symbol(), " ", "no left bar");
        assert_eq!(buf[(46, 0)].symbol(), icons::glyph(ViewIcon::Diagram, IconMode::Nerd));
        assert_eq!(
            buf[(46, 0)].fg,
            theme.color(Token::Text),
            "selected icon is the text colour"
        );
        // Unselected icons are dim and not on the chip.
        assert_eq!(buf[(43, 0)].fg, theme.color(Token::Dim));
        assert_ne!(buf[(42, 0)].bg, theme.color(Token::SelectedBg));
        assert_eq!(buf[(49, 0)].fg, theme.color(Token::Dim));
        assert_ne!(buf[(48, 0)].bg, theme.color(Token::SelectedBg));
        // Nothing is outlined: the row above and below does not exist, and the chip has no border glyph.
        assert!(!row(&buf, 0).contains('▎') && !row(&buf, 0).contains('▏'));
    }

    #[test]
    fn badges_show_dot_count_and_nothing() {
        let theme = Theme::default();
        let (buf, _) = draw_at(60, IconMode::Nerd, true, 0, &slots(), 0);
        // Slot 0 (agents, selected) at 42: badge cell 44 shows the count.
        assert_eq!(buf[(44, 0)].symbol(), "2");
        // Slot 1 (diagram) at 45: badge cell 47 shows the dot, in warning.
        assert_eq!(buf[(47, 0)].symbol(), "•");
        assert_eq!(buf[(47, 0)].fg, theme.color(Token::Warning));
        // Slot 3 (files) at 51: badge cell 53 is empty.
        assert_eq!(buf[(53, 0)].symbol(), " ");
    }

    #[test]
    fn count_from_ten_up_shows_plus() {
        let mut list = slots();
        list[0].badge = Badge::Count(9);
        let (buf, _) = draw_at(60, IconMode::Nerd, true, 0, &list, 1);
        assert_eq!(buf[(44, 0)].symbol(), "9");
        list[0].badge = Badge::Count(10);
        let (buf, _) = draw_at(60, IconMode::Nerd, true, 0, &list, 1);
        assert_eq!(buf[(44, 0)].symbol(), "+");
    }

    #[test]
    fn dot_pulses_with_motion_and_stays_bright_under_low_motion() {
        let dim_at = |ms: u64, low: bool| {
            let (buf, _) = draw_at(60, IconMode::Nerd, low, ms, &slots(), 0);
            buf[(47, 0)].modifier.contains(Modifier::DIM)
        };
        assert!(!dim_at(0, false), "the pulse starts bright");
        assert!(dim_at(800, false), "the dim half of the pulse");
        assert!(!dim_at(800, true), "low motion: the dot is drawn still and bright");
    }

    #[test]
    fn loading_underline_shimmers_with_motion_and_is_steady_under_low_motion() {
        let theme = Theme::default();
        // The loading slot is index 2, at column 48 (60 - 3 - 15 + 6).
        let colours = |ms: u64, low: bool| -> Vec<Color> {
            let (buf, _) = draw_at(60, IconMode::Nerd, low, ms, &slots(), 0);
            (48..51).map(|x| buf[(x, 0)].underline_color).collect()
        };
        let a = colours(0, false);
        let b = colours(500, false);
        assert_ne!(a, b, "the bright part moved across the underline");
        assert!(a.contains(&theme.color(Token::Accent)));
        assert!(a.contains(&theme.color(Token::Dim)));
        assert_eq!(colours(0, true), vec![theme.color(Token::Accent); 3]);
        assert_eq!(colours(500, true), vec![theme.color(Token::Accent); 3]);
    }

    #[test]
    fn fit_whole_tags_keeps_whole_tags_only() {
        assert_eq!(fit_whole_tags("docs.rs", 7), "docs.rs");
        assert_eq!(
            fit_whole_tags("docs.rs", 6),
            "",
            "a host that does not fit whole is dropped, not cut"
        );
        assert_eq!(
            fit_whole_tags("shop.example.test ● driving", 27),
            "shop.example.test ● driving"
        );
        assert_eq!(
            fit_whole_tags("shop.example.test ● driving", 25),
            "shop.example.test",
            "the driving tag goes whole"
        );
        assert_eq!(fit_whole_tags("docs.rs ● driving", 7), "docs.rs");
        assert_eq!(fit_whole_tags("docs.rs ● driving", 3), "");
        assert_eq!(fit_whole_tags("2/3 running", 5), "", "one tag: whole or nothing");
        assert_eq!(fit_whole_tags("● driving", 4), "");
        assert_eq!(fit_whole_tags("", 0), "");
    }

    #[test]
    fn meta_at_60_and_120_columns_shows_whole_tags_only() {
        let theme = Theme::default();
        // At 44 columns the second tag does not fit beside the name, so it goes whole.
        for (total, meta, expected) in [
            (60, "docs.rs", "docs.rs"),
            (60, "docs.rs ● driving", "docs.rs ● driving"),
            (120, "docs.rs", "docs.rs"),
            (120, "docs.rs ● driving", "docs.rs ● driving"),
            (44, "docs.rs ● driving", "docs.rs"),
        ] {
            let list = slots();
            let area = Rect::new(0, 0, total, 1);
            let mut buf = Buffer::empty(area);
            let header = Header {
                title: "Browser",
                meta,
                icon: ViewIcon::Browser,
                slots: &list,
                selected: 2,
                keys: false,
                names: &[],
            };
            let look = Look {
                mode: IconMode::Ascii,
                clock: Clock {
                    ms: 0,
                    low_motion: true,
                },
                theme: &theme,
            };
            let hits = draw(area, &mut buf, &header, look);
            let line = row(&buf, 0);
            let strip_x = hits.slots.first().map_or(hits.button.x, |(_, r)| r.x);
            let left: String = (0..strip_x).map(|x| buf[(x, 0)].symbol().to_string()).collect();
            assert!(!left.contains('…'), "{total} columns: no cut tag in {left:?}");
            let (_, after) = left
                .split_once("Browser")
                .unwrap_or_else(|| panic!("no name in {line:?}"));
            assert_eq!(after.trim(), expected, "{total} columns: the meta of {line:?}");
        }
    }

    #[test]
    fn the_button_shows_in_every_mode_and_at_narrow_widths() {
        for (mode, glyph, cols) in [
            (IconMode::Nerd, "\u{F013E}", 3),
            (IconMode::Unicode, "»", 3),
            (IconMode::Ascii, ">>", 4),
        ] {
            for width in [60u16, 36, 20, 12] {
                let (buf, hits) = draw_at(width, mode, true, 0, &slots(), 0);
                assert_eq!(hits.button, Rect::new(width - cols, 0, cols, 1), "{mode:?} at {width}");
                let line = row(&buf, 0);
                assert!(line.contains(glyph), "{mode:?} at {width}: {line:?}");
                let first: String = glyph.chars().take(1).collect();
                assert_eq!(buf[(hits.button.x + 1, 0)].symbol(), first);
            }
        }
        let (_, hits) = draw_at(12, IconMode::Nerd, true, 0, &slots(), 0);
        assert!(hits.slots.is_empty(), "slots give way before the button");
    }

    /// The strip of two cells at the first view: the view and one count after it. With more cells, the current view ends
    /// the window, a count on each side of it.
    #[test]
    fn the_window_ends_at_the_current_view() {
        assert_eq!(window(9, 4, 5), (2, 5));
        assert_eq!(window(9, 8, 5), (5, 9));
        let many: Vec<Slot> = slots().into_iter().chain(slots()).collect();
        let width = (1..40)
            .find(|&w| slots_that_fit(many.len(), w, IconMode::Nerd) == 2)
            .expect("a width with two cells");
        let (_, hits) = draw_at(width, IconMode::Nerd, true, 0, &many, 0);
        let shown: Vec<usize> = hits.slots.iter().map(|&(i, _)| i).collect();
        assert_eq!(shown, [0, 1], "the current view, then one count");
    }

    /// With two cells and views on both sides, the current view is still on the strip, beside one count.
    #[test]
    fn the_current_view_is_on_a_strip_of_two_cells() {
        assert_eq!(window(9, 3, 2), (3, 4));
        assert_eq!(window(9, 8, 2), (8, 9), "the last one: the count before it");
        assert_eq!(window(9, 0, 2), (0, 1), "the first one: the count after it");
        let many: Vec<Slot> = slots().into_iter().chain(slots()).collect();
        let width = (1..40)
            .find(|&w| slots_that_fit(many.len(), w, IconMode::Nerd) == 2)
            .expect("a width with two cells");
        let (buf, hits) = draw_at(width, IconMode::Nerd, true, 0, &many, 3);
        let shown: Vec<usize> = hits.slots.iter().map(|&(i, _)| i).collect();
        assert_eq!(shown, [2, 3], "one count, then the current view");
        let text: String = (0..width).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(text.contains(&format!("+{}", many.len() - 1)), "{text}");
    }

    /// The current view is always on the strip: past the first window the strip ends at it, with a count before it.
    #[test]
    fn the_strip_follows_the_current_view() {
        let many: Vec<Slot> = slots().into_iter().chain(slots()).collect();
        let (_, hits) = draw_at(36, IconMode::Nerd, true, 0, &many, 9);
        let shown: Vec<usize> = hits.slots.iter().map(|&(i, _)| i).collect();
        assert_eq!(
            shown,
            vec![3, 4, 5, 6, 7, 8, 9],
            "the count of four, then the views up to the current one"
        );
        let (_, hits) = draw_at(36, IconMode::Nerd, true, 0, &many, 5);
        let shown: Vec<usize> = hits.slots.iter().map(|&(i, _)| i).collect();
        assert_eq!(
            shown,
            vec![0, 1, 2, 3, 4, 5, 6],
            "a current view inside the first window keeps the start, with the count after"
        );
    }

    /// With every name fitting beside the left part, the tabs show their names with the icons; otherwise the icons only.
    /// The unicode strip is the names when every name fits, and every character of it is in the console repertoire.
    #[test]
    fn unicode_tabs_are_their_names_and_draw_only_console_characters() {
        let names: Vec<String> = ["Agents", "Diagrams", "Browser", "Files", "Todo"]
            .map(str::to_owned)
            .to_vec();
        let list = slots();
        let theme = Theme::default();
        let look = Look {
            mode: IconMode::Unicode,
            clock: Clock {
                ms: 0,
                low_motion: true,
            },
            theme: &theme,
        };
        let area = Rect::new(0, 0, 140, 1);
        let mut buf = Buffer::empty(area);
        let header = Header {
            title: "Agents",
            meta: "2/3 running",
            icon: ViewIcon::Agents,
            slots: &list,
            selected: 0,
            keys: true,
            names: &names,
        };
        draw(area, &mut buf, &header, look);
        let row: String = (0..140).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(
            row.contains("Diagrams") && row.contains("Browser"),
            "the names are the tabs: {row:?}"
        );
        for ch in row.chars() {
            assert!(spidair_testkit::repertoire::in_repertoire(ch), "{ch:?} in {row:?}");
        }
    }

    /// Narrow, the unicode strip falls back to the initials: one letter a tab, and no name.
    #[test]
    fn narrow_unicode_tabs_are_initials() {
        let names: Vec<String> = ["Agents", "Diagrams", "Browser", "Files", "Todo"]
            .map(str::to_owned)
            .to_vec();
        let list = slots();
        let theme = Theme::default();
        let look = Look {
            mode: IconMode::Unicode,
            clock: Clock {
                ms: 0,
                low_motion: true,
            },
            theme: &theme,
        };
        let area = Rect::new(0, 0, 60, 1);
        let mut buf = Buffer::empty(area);
        let header = Header {
            title: "Agents",
            meta: "",
            icon: ViewIcon::Agents,
            slots: &list,
            selected: 0,
            keys: false,
            names: &names,
        };
        draw(area, &mut buf, &header, look);
        let row: String = (0..60).map(|x| buf[(x, 0)].symbol()).collect();
        assert!(!row.contains("Diagrams"), "no names when narrow: {row:?}");
        assert!(
            row.contains('A') && row.contains('D'),
            "the initials of the views: {row:?}"
        );
    }

    #[test]
    fn names_come_with_the_icons_when_every_name_fits() {
        let names: Vec<String> = ["Agents", "Diagrams", "Browser", "Files", "Todo"]
            .map(str::to_owned)
            .to_vec();
        let theme = Theme::default();
        let list = slots();
        let look = |mode| Look {
            mode,
            clock: Clock {
                ms: 0,
                low_motion: true,
            },
            theme: &theme,
        };
        let header = Header {
            title: "Agents",
            meta: "",
            icon: ViewIcon::Agents,
            slots: &list,
            selected: 0,
            keys: false,
            names: &names,
        };
        let area = Rect::new(0, 0, 120, 1);
        let mut buf = Buffer::empty(area);
        let hits = draw(area, &mut buf, &header, look(IconMode::Nerd));
        let line = row(&buf, 0);
        assert!(line.contains("Diagrams") && line.contains("Todo"), "{line:?}");
        let widths: Vec<u16> = hits.slots.iter().map(|(_, r)| r.width).collect();
        assert_eq!(widths, vec![12, 14, 13, 11, 10], "name width plus glyph, pad and badge");
        assert_eq!(
            hits.slots[1].1.x,
            hits.slots[0].1.right(),
            "the cells follow each other"
        );
        let mut buf = Buffer::empty(Rect::new(0, 0, 60, 1));
        let hits = draw(Rect::new(0, 0, 60, 1), &mut buf, &header, look(IconMode::Nerd));
        assert!(!row(&buf, 0).contains("Diagrams"), "{:?}", row(&buf, 0));
        assert_eq!(hits.slots[0].1.width, slot_width(IconMode::Nerd));
    }

    #[test]
    fn non_loading_slots_have_no_underline() {
        let (buf, _) = draw_at(60, IconMode::Nerd, false, 0, &slots(), 0);
        assert!(!buf[(42, 0)].modifier.contains(Modifier::UNDERLINED));
        assert!(buf[(48, 0)].modifier.contains(Modifier::UNDERLINED));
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

        /// The side-panel header cut fits its columns, for any text.
        #[test]
        fn fit_fits_the_columns(text in hostile_text(), cols in 0usize..60) {
            prop_assert!(UnicodeWidthStr::width(fit(&text, cols).as_str()) <= cols);
        }

    }
}
