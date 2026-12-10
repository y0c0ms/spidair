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
//! columns remain for the left part, and counts the rest below.
//!
//! Nothing is dropped in silence: when the tabs do not all fit, the last drawn slot becomes a dim `+N` (`+4` for ten
//! views in six slots) — same width, and not a click target. And while the column has the keys the left part prefixes
//! the current tab's `alt+N` number (`1·◉ Agents`), which is the only place the strip and the foot hint's `alt+1-9`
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
    /// The column has the keys: the left part prefixes the current tab's `alt+N` number (`1·◉ Agents`), so the strip's
    /// unnumbered icons and the foot hint's `alt+1-9` meet somewhere.
    pub(super) keys: bool,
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
    /// The rectangle of each drawn slot, by slot index.
    pub(super) slots: Vec<(usize, Rect)>,
    /// The collapse button (empty when the area is empty).
    pub(super) button: Rect,
}

/// Draws the header into the one-row `area` and returns the hit rectangles.
pub(super) fn draw(area: Rect, buf: &mut Buffer, header: &Header<'_>, look: Look<'_>) -> Hits {
    if area.width == 0 || area.height == 0 {
        return Hits::default();
    }
    let sw = slot_width(look.mode);
    let fit = slots_that_fit(header.slots.len(), area.width, look.mode);
    // Slots that do not fit are not silently dropped: the last one drawn becomes a dim `+N` (`+N` names the views the
    // strip cannot show), so the strip always says how many tabs there are.
    let more = fit < header.slots.len();
    let drawn = if more { fit.saturating_sub(1) } else { fit };
    let strip_w = u16::try_from(fit).unwrap_or(0) * sw;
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
    let slots = strip(buf, area.y, strip_x, header, drawn, look);
    // `fit == 0` is a header too narrow for even one slot: there is no cell to count in, and the button keeps its own.
    if more && fit > 0 {
        let x = strip_x + u16::try_from(drawn).unwrap_or(0) * sw;
        let hidden = header.slots.len().saturating_sub(drawn);
        let label = if hidden < 10 {
            format!("+{hidden}")
        } else {
            "+".to_owned()
        };
        buf.set_stringn(
            x + 1,
            area.y,
            &label,
            usize::from(sw.saturating_sub(1)),
            look.theme.fg(Token::Dim),
        );
    }
    left(area, strip_x, header, look, buf);
    Hits { slots, button }
}

/// Columns the current tab's number takes (`1·`).
const NUM_COLS: u16 = 2;

/// The left part: the tab's number (while the column has the keys), the icon, the name and the meta, cut to the columns
/// before the strip.
fn left(area: Rect, strip_x: u16, header: &Header<'_>, look: Look<'_>, buf: &mut Buffer) {
    let (mode, theme) = (look.mode, look.theme);
    let x0 = area.x + 1;
    let avail = usize::from(strip_x.saturating_sub(x0 + 1));
    let cw = icons::cell_width(mode);
    let glyph = icons::glyph(header.icon, mode);
    let text = theme.fg(Token::Text);
    let mut x = x0;
    let icon_cols = usize::from(cw) + 1;
    // The number is worth the columns only while the name still fits whole: the name says which tab this is, the
    // number is a nicety, so a column too narrow for both keeps the name. Only the first nine tabs have an `alt+N` key,
    // so a later tab shows no number.
    let numbered =
        header.keys && header.selected < 9 && avail >= icon_cols + usize::from(NUM_COLS) + header.title.width();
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
    let name = fit(header.title, room);
    buf.set_stringn(x, area.y, &name, room, text.add_modifier(Modifier::BOLD));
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

/// The strip: one slot per view (the first `fit`), the selected one on a chip. Returns the hit rectangles.
fn strip(
    buf: &mut Buffer,
    y: u16,
    strip_x: u16,
    header: &Header<'_>,
    fit: usize,
    look: Look<'_>,
) -> Vec<(usize, Rect)> {
    let (mode, theme) = (look.mode, look.theme);
    let sw = slot_width(mode);
    let cw = icons::cell_width(mode);
    let mut hits = Vec::with_capacity(fit);
    for (i, slot) in header.slots.iter().take(fit).enumerate() {
        let x = strip_x + u16::try_from(i).unwrap_or(0) * sw;
        let rect = Rect::new(x, y, sw, 1);
        let selected = i == header.selected;
        if selected {
            buf.set_style(rect, theme.bg(Token::SelectedBg));
        }
        let fg = if selected {
            theme.fg(Token::Text)
        } else {
            theme.fg(Token::Dim)
        };
        buf.set_stringn(x + 1, y, icons::glyph(slot.icon, mode), usize::from(cw), fg);
        if slot.loading {
            shimmer_underline(buf, x, y, sw, look.clock, theme);
        }
        badge(buf, Rect::new(x + sw - 1, y, 1, 1), slot.badge, look);
        hits.push((i, rect));
    }
    hits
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
            6,
            "(36 - 2 - 8 - 3) / 3 slots of room: six icons and the `+4` for the rest"
        );
        assert_eq!(hits.button, Rect::new(33, 0, 3, 1), "the button stays while slots drop");
        assert_eq!(fit("abcdef", 4), "abc…");
        assert_eq!(fit("ab", 4), "ab");
        assert_eq!(fit("abc", 0), "");
    }

    /// Slots that do not fit are not dropped in silence: the last cell of the strip counts them (`+4` for ten views in
    /// six slots), same width, and it is not a click target.
    #[test]
    fn slots_that_do_not_fit_show_as_a_dim_count() {
        let theme = Theme::default();
        let many: Vec<Slot> = slots().into_iter().chain(slots()).collect();
        let (buf, hits) = draw_at(36, IconMode::Nerd, true, 0, &many, 0);
        let cells: Vec<String> = (0..36).map(|x| buf[(x, 0)].symbol().to_owned()).collect();
        let at = u16::try_from(cells.iter().position(|c| c == "+").expect("the count is drawn")).unwrap_or(0);
        assert_eq!(buf[(at, 0)].symbol(), "+");
        assert_eq!(buf[(at + 1, 0)].symbol(), "4", "ten views in six slots hide four");
        assert_eq!(buf[(at, 0)].fg, theme.color(Token::Dim), "dim, not a badge");
        assert_eq!(hits.slots.len(), 6, "the count is not a slot");
        assert!(
            hits.slots
                .iter()
                .all(|&(i, r)| i < 6 && !r.contains(ratatui::layout::Position::new(at, 0))),
            "no hit on the count"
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
        for total in [60, 120] {
            for meta in ["docs.rs", "docs.rs ● driving"] {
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
                let shown = after.trim();
                assert!(
                    shown.is_empty() || meta == shown || meta.starts_with(&format!("{shown} ")),
                    "{total} columns: {shown:?} is not a whole-tag prefix of {meta:?}"
                );
            }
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
