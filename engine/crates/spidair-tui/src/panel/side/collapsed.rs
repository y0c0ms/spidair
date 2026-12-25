//! The collapsed side panel: an icon rail on the right edge.
//!
//! The rail is the divider column, the glyph cells and one badge cell: 3 columns in Nerd and unicode, 4 in ascii (its
//! `>>` and `<<` button is two cells wide), see [`width`]. The expand button (`«`, see [`icons::expand_glyph`]) is the FIRST item at
//! the top of the rail, above the icons, as the expanded header's collapse button is at its own top-right; the tab icons
//! are stacked one per row under it, in the current icon mode, and the current tab sits on the selected chip like in the
//! header strip. The badges stay: the unseen dot (pulsing, still with low motion), the count (`+` from ten up), and a
//! loading view's shimmering underline. A rail too short for every icon drops the trailing icons, never the button: it
//! is laid out first, so the icons lose the slots. The badge and shimmer drawing is the header's ([`header::badge`]).
//!
//! The main area's own views ([`crate::panel::tabs`]) stack at the BOTTOM of the rail, under a blank row that separates
//! them from the side views: the Agent, the files open in the edit pane (a `●` while one is dirty) and the runs. A click
//! on one switches the main view exactly as its tab does, and the current one sits on the selected chip. A rail too
//! short for everything keeps the side views first and the current main view's icon with them: only the other main
//! icons, and then the trailing side icons, lose their rows.
//!
//! The divider column itself is drawn by the panel; [`draw`] returns the hit rectangles.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::header::{self, Look, Slot};
use super::icons;
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::theme::Token;

/// Columns of the rail in `mode`: the divider, the glyph cells and the badge cell.
pub(super) fn width(mode: IconMode) -> u16 {
    icons::cell_width(mode).max(icons::button_width(mode)) + 2
}

/// What the rail shows.
#[derive(Debug, Clone, Copy)]
pub(super) struct Rail<'a> {
    /// Every side view, in order.
    pub(super) slots: &'a [Slot],
    /// Index of the current side view in `slots`.
    pub(super) selected: usize,
    /// The main area's views, in tab order (the Agent first); empty hides the bottom block.
    pub(super) main: &'a [MainSlot],
    /// Index of the main view on show in `main`.
    pub(super) main_selected: usize,
}

/// One of the main area's views as the rail draws it: its glyph, and whether a file holds unsaved text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MainSlot {
    /// The glyph of the view (the tab strip's own icon).
    pub(super) icon: &'static str,
    /// A file whose buffer differs from the file on disk gets the `●` badge.
    pub(super) dirty: bool,
}

/// What [`draw`] drew: where to click.
#[derive(Debug, Clone, Default)]
pub(super) struct Hits {
    /// The rectangle of each drawn icon, by slot index.
    pub(super) icons: Vec<(usize, Rect)>,
    /// The rectangle of each drawn main-view icon, by index in `Rail::main`.
    pub(super) main: Vec<(usize, Rect)>,
    /// The expand button (empty when the area is empty).
    pub(super) button: Rect,
}

/// Draws the rail into `area` (the whole panel column, divider included) and returns the hit rectangles.
pub(super) fn draw(area: Rect, buf: &mut Buffer, rail: &Rail<'_>, look: Look<'_>) -> Hits {
    if area.width < 2 || area.height == 0 {
        return Hits::default();
    }
    let (mode, theme) = (look.mode, look.theme);
    let cw = icons::cell_width(mode).max(icons::button_width(mode));
    let x = area.x + 1;
    let cells = (cw + 1).min(area.width - 1);
    let mut hits = Hits {
        // The expand button is laid out first, on the top row: the rail's first item, above the first icon, the way the
        // expanded header's collapse button sits at its own top-right. It must always be visible, so the icons take the
        // rows under it and lose the slots when the rail is too short for all of them.
        button: Rect::new(x, area.y, cells, 1),
        ..Hits::default()
    };
    buf.set_stringn(
        x,
        area.y,
        icons::expand_glyph(mode),
        usize::from(cw),
        theme.fg(Token::Text),
    );
    let rows = usize::from(area.height - 1);
    let plan = Plan::new(rows, rail.slots.len(), rail.main.len(), rail.main_selected);
    for (i, slot) in rail.slots.iter().take(plan.side_rows).enumerate() {
        let y = area.y + 1 + u16::try_from(i).unwrap_or(0);
        let rect = Rect::new(x, y, cells, 1);
        let selected = i == rail.selected;
        if selected {
            buf.set_style(rect, theme.bg(Token::SelectedBg));
        }
        let fg = if selected {
            theme.fg(Token::Text)
        } else {
            theme.fg(Token::Dim)
        };
        buf.set_stringn(x, y, icons::glyph(slot.icon, mode), usize::from(cw), fg);
        if slot.loading {
            header::shimmer_underline(buf, x, y, cells, look.clock, theme);
        }
        header::badge(buf, Rect::new(x + cells - 1, y, 1, 1), slot.badge, look);
        hits.icons.push((i, rect));
    }
    // The main area's views sit at the bottom of the rail, under the blank row that separates them from the side
    // views (the rows the plan left over stay between the two blocks, so each block keeps its own edge).
    let main_top = area
        .bottom()
        .saturating_sub(u16::try_from(plan.main.len()).unwrap_or(u16::MAX));
    for (i, slot) in plan.main.iter().enumerate() {
        let y = main_top + u16::try_from(i).unwrap_or(0);
        if y >= area.bottom() {
            break;
        }
        let rect = Rect::new(x, y, cells, 1);
        let selected = *slot == rail.main_selected;
        if selected {
            buf.set_style(rect, theme.bg(Token::SelectedBg));
        }
        let fg = if selected {
            theme.fg(Token::Text)
        } else {
            theme.fg(Token::Dim)
        };
        buf.set_stringn(x, y, rail.main[*slot].icon, usize::from(cw), fg);
        if rail.main[*slot].dirty {
            buf.set_stringn(x + cells - 1, y, glyphs(mode).mark, 1, theme.fg(Token::Warning));
        }
        hits.main.push((*slot, rect));
    }
    hits
}

/// Which rail rows are drawn: the side views from the top, the main area's views at the bottom, and the blank row
/// between them. The side views come first (they are the column's own), but the main view on show always keeps its icon.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Plan {
    /// Side icons drawn, from the top.
    side_rows: usize,
    /// Blank rows between the two blocks.
    gap: usize,
    /// The indices (in the rail's `main`) of the main icons drawn, in order.
    main: Vec<usize>,
}

impl Plan {
    /// The plan for `rows` rows below the expand button, with `side` side icons and `main` main views, the one at
    /// `selected` on show.
    fn new(rows: usize, side: usize, main: usize, selected: usize) -> Self {
        if main == 0 {
            return Self {
                side_rows: side.min(rows),
                gap: 0,
                main: Vec::new(),
            };
        }
        // The current main view is never dropped; the blank row between the blocks goes before any other main icon.
        let mut chosen = vec![selected.min(main - 1)];
        let mut taken = chosen.len();
        let mut side_rows = side.min(rows.saturating_sub(taken));
        // Slack the side icons do not need goes to the other main icons, in tab order.
        let mut gap = 0;
        for candidate in 0..main {
            if chosen.contains(&candidate) {
                continue;
            }
            let need = 1 + usize::from(gap == 0);
            if rows < side_rows + taken + need {
                break;
            }
            gap = 1;
            chosen.push(candidate);
            taken += 1;
        }
        // With the room left, the blank row separates the blocks so the main icons do not read as side views.
        if !chosen.is_empty() && side_rows > 0 && rows > side_rows + taken {
            gap = 1;
        }
        side_rows = side_rows.min(rows.saturating_sub(taken + gap));
        // The order on screen is the tab order, whatever order they were chosen in.
        chosen.sort_unstable();
        Self {
            side_rows,
            gap: if side_rows > 0 { gap } else { 0 },
            main: chosen,
        }
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Modifier;

    use super::*;
    use crate::panel::side::{Badge, ViewIcon};
    use crate::theme::Theme;

    /// Five views: an agent count, a diagram with a dot, a loading browser, files with a count, todo.
    fn slots() -> Vec<Slot> {
        let s = |icon, badge, loading| Slot { icon, badge, loading };
        vec![
            s(ViewIcon::Agents, Badge::Count(2), false),
            s(ViewIcon::Diagram, Badge::Dot, false),
            s(ViewIcon::Browser, Badge::None, true),
            s(ViewIcon::Files, Badge::Count(12), false),
            s(ViewIcon::Todo, Badge::None, false),
        ]
    }

    fn rows(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_string()).collect())
            .collect()
    }

    /// The main area's views the rail stacks at its bottom: the Agent, a dirty file and a run.
    fn main_slots(mode: IconMode) -> Vec<MainSlot> {
        vec![
            MainSlot {
                icon: crate::panel::tabs::glyph(&crate::panel::tabs::Current::Agent, mode),
                dirty: false,
            },
            MainSlot {
                icon: crate::panel::tabs::glyph(&crate::panel::tabs::Current::File("a.txt".into()), mode),
                dirty: true,
            },
            MainSlot {
                icon: crate::panel::tabs::glyph(&crate::panel::tabs::Current::Run("r".into()), mode),
                dirty: false,
            },
        ]
    }

    /// The rail in `mode` on a `height`-row column, the divider drawn as the panel does, view `selected` current and
    /// no main-view icons.
    fn draw_at(mode: IconMode, height: u16, selected: usize, ms: u64, low_motion: bool) -> (Buffer, Hits) {
        draw_with(mode, height, selected, &[], 0, ms, low_motion)
    }

    /// The rail with the main area's views at its bottom, the one at `main_selected` on show.
    #[expect(
        clippy::too_many_arguments,
        reason = "a test's rail: its size, its two selections, the main views, the clock and the motion switch"
    )]
    fn draw_with(
        mode: IconMode,
        height: u16,
        selected: usize,
        main: &[MainSlot],
        main_selected: usize,
        ms: u64,
        low_motion: bool,
    ) -> (Buffer, Hits) {
        let w = width(mode);
        let area = Rect::new(0, 0, w, height);
        let mut buf = Buffer::empty(area);
        for y in 0..height {
            buf.set_stringn(0, y, "│", 1, ratatui::style::Style::default());
        }
        let theme = Theme::default();
        let look = Look {
            mode,
            clock: header::Clock { ms, low_motion },
            theme: &theme,
        };
        let list = slots();
        let rail = Rail {
            slots: &list,
            selected,
            main,
            main_selected,
        };
        let hits = draw(area, &mut buf, &rail, look);
        (buf, hits)
    }

    /// The rail as the snapshot shows it: the rows, then the chip rows marked.
    fn snapshot(mode: IconMode, height: u16) -> String {
        snapshot_with(mode, height, &[], 0)
    }

    /// The rail with the main area's views, as the snapshot shows it.
    fn snapshot_with(mode: IconMode, height: u16, main: &[MainSlot], main_selected: usize) -> String {
        let chip = Theme::default().color(Token::SelectedBg);
        let (buf, _) = draw_with(mode, height, 0, main, main_selected, 0, true);
        let mark = |x, y| if buf[(x, y)].bg == chip { '^' } else { ' ' };
        let chips: Vec<String> = (0..height)
            .map(|y| (0..buf.area.width).map(|x| mark(x, y)).collect())
            .collect();
        format!("{}\n--\n{}", rows(&buf).join("\n"), chips.join("\n"))
    }

    #[test]
    fn rail_snapshot_nerd() {
        insta::assert_snapshot!("rail_nerd", snapshot(IconMode::Nerd, 8));
    }

    #[test]
    fn rail_snapshot_unicode() {
        insta::assert_snapshot!("rail_unicode", snapshot(IconMode::Unicode, 8));
    }

    #[test]
    fn rail_snapshot_ascii() {
        insta::assert_snapshot!("rail_ascii", snapshot(IconMode::Ascii, 8));
    }

    #[test]
    fn short_rail_snapshot_drops_icons_and_keeps_the_button() {
        insta::assert_snapshot!("rail_short_unicode", snapshot(IconMode::Unicode, 3));
    }

    #[test]
    fn widths_are_three_columns_in_nerd_and_unicode_and_four_in_ascii() {
        assert_eq!(width(IconMode::Nerd), 3);
        assert_eq!(width(IconMode::Unicode), 3);
        assert_eq!(width(IconMode::Ascii), 4, "the ascii collapse chevron is two columns");
    }

    #[test]
    fn icons_are_hit_per_row_and_the_button_is_the_first_row() {
        for (mode, cells) in [(IconMode::Unicode, 2), (IconMode::Ascii, 3)] {
            let (buf, hits) = draw_at(mode, 8, 0, 0, true);
            assert_eq!(hits.icons.len(), 5);
            // The expand button is the first item at the top, the expanded header's collapse button's mirror. (The ascii
            // glyph is two columns wide, so the row is compared, not one cell.)
            let top: String = (1..=cells).map(|x| buf[(x, 0)].symbol()).collect();
            assert_eq!(
                top.trim_end(),
                icons::expand_glyph(mode),
                "{mode:?}: the glyph on the top row"
            );
            assert_eq!(
                hits.button,
                Rect::new(1, 0, cells, 1),
                "{mode:?}: the button's hit rectangle"
            );
            // The icons keep their columns, one row lower.
            assert_eq!(
                hits.icons[0],
                (0, Rect::new(1, 1, cells, 1)),
                "{mode:?}: the first icon"
            );
            assert_eq!(
                hits.icons[2],
                (2, Rect::new(1, 3, cells, 1)),
                "{mode:?}: the third icon"
            );
            assert_eq!(
                buf[(1, 1)].symbol(),
                icons::glyph(ViewIcon::Agents, mode),
                "{mode:?}: agents under it"
            );
        }
    }

    #[test]
    fn a_short_rail_keeps_the_button_on_the_top_row_and_drops_trailing_icons() {
        for (height, kept) in [(1u16, 0usize), (2, 1), (3, 2), (6, 5), (9, 5)] {
            let (buf, hits) = draw_at(IconMode::Unicode, height, 0, 0, true);
            // The button is laid out first, so it is always on screen: the icons lose the slots, never it.
            assert_eq!(
                buf[(1, 0)].symbol(),
                "«",
                "the button on the top row at height {height}"
            );
            assert_eq!(
                hits.button,
                Rect::new(1, 0, 2, 1),
                "the button's hit rectangle at height {height}"
            );
            assert_eq!(hits.icons.len(), kept, "height {height}");
            for (i, (slot, rect)) in hits.icons.iter().enumerate() {
                assert_eq!(*slot, i, "height {height}: the slots stay in order");
                assert_eq!(
                    rect.y,
                    1 + u16::try_from(i).unwrap_or(0),
                    "height {height}: icon {i} is under the button"
                );
                assert!(rect.y < height, "height {height}: icon {i} is on the rail");
            }
        }
    }

    #[test]
    fn current_chip_dot_and_count_show() {
        let theme = Theme::default();
        let (buf, _) = draw_at(IconMode::Unicode, 8, 1, 0, true);
        // The second view's chip is the row under the expand button; the button has no chip of its own.
        for x in 1..3 {
            assert_eq!(buf[(x, 2)].bg, theme.color(Token::SelectedBg));
            assert_ne!(buf[(x, 1)].bg, theme.color(Token::SelectedBg));
        }
        assert_eq!(buf[(2, 1)].symbol(), "2");
        assert_eq!(buf[(2, 2)].symbol(), "•");
        assert_eq!(buf[(2, 4)].symbol(), "+");
        assert_eq!(buf[(1, 2)].fg, theme.color(Token::Text));
        assert_eq!(buf[(1, 1)].fg, theme.color(Token::Dim));
    }

    #[test]
    fn the_main_views_snapshot_at_the_bottom_under_a_blank_row() {
        // The Agent (index 0 of the main views) is the view on show here: its chip is the lowest block's first row.
        for (mode, name, current) in [
            (IconMode::Unicode, "rail_main_unicode", 0),
            (IconMode::Nerd, "rail_main_nerd", 1),
            (IconMode::Ascii, "rail_main_ascii", 2),
        ] {
            let main = main_slots(mode);
            insta::assert_snapshot!(name, snapshot_with(mode, 12, &main, current));
        }
    }

    #[test]
    fn the_main_icons_are_hit_at_the_bottom_under_a_blank_row() {
        let main = main_slots(IconMode::Unicode);
        let height = 12;
        let (buf, hits) = draw_with(IconMode::Unicode, height, 0, &main, 1, 0, true);
        assert_eq!(hits.main.len(), 3, "every main view is on this rail");
        // Side views: the button on row 0, then one icon per row; the blank row; then the three main icons at the
        // bottom of the rail, in tab order.
        let first_main_y = height - 3;
        for (i, (index, rect)) in hits.main.iter().enumerate() {
            assert_eq!(*index, i, "the main icons keep their order");
            assert_eq!(rect.y, first_main_y + u16::try_from(i).unwrap(), "main icon {i}");
            assert_eq!(rect.x, 1);
        }
        let blank = first_main_y - 1;
        assert_eq!(
            rows(&buf)[usize::from(blank)].trim_end(),
            "│",
            "a blank row divides them"
        );
        assert_eq!(buf[(1, first_main_y + 1)].symbol(), "F", "the file's glyph");
        assert_eq!(buf[(2, first_main_y + 1)].symbol(), "•", "the dirty file's badge");
        // The main view on show has the chip; the Agent beside it does not.
        let chip = Theme::default().color(Token::SelectedBg);
        assert_eq!(buf[(1, first_main_y + 1)].bg, chip);
        assert_ne!(buf[(1, first_main_y)].bg, chip);
    }

    #[test]
    fn a_short_rail_keeps_the_side_icons_and_the_current_main_icon() {
        let main = main_slots(IconMode::Unicode);
        // Five rows below the button: four side icons from the top, then the current main view (the run, 2) at the
        // bottom. No blank row fits, and no other main icon does.
        let (buf, hits) = draw_with(IconMode::Unicode, 6, 0, &main, 2, 0, true);
        assert_eq!(hits.icons.len(), 4, "the side icons keep the top");
        assert_eq!(hits.main.len(), 1, "only the current main view");
        assert_eq!(hits.main[0].0, 2, "the run's icon is the one kept");
        assert_eq!(buf[(1, 5)].symbol(), "R", "the run's glyph on the last row");
        let text = rows(&buf).join("\n");
        assert!(text.contains('F'), "the side views keep the top: {text}");
        assert!(text.contains('•'), "and their badges: {text}");
        // Room for nothing but the button and one row: the current main icon is still there and no side icon is.
        let (buf, hits) = draw_with(IconMode::Unicode, 2, 0, &main, 1, 0, true);
        assert_eq!(hits.main.len(), 1);
        assert_eq!(hits.main[0].1.y, 1);
        assert_eq!(buf[(1, 1)].symbol(), "F", "the current main view's icon");
        assert_eq!(hits.icons.len(), 0, "the side icons gave their rows away");
        // A rail with no main views keeps exactly what it always did.
        let (_, hits) = draw_with(IconMode::Unicode, 8, 0, &[], 0, 0, true);
        assert_eq!(hits.icons.len(), 5);
        assert_eq!(hits.main.len(), 0);
    }

    #[test]
    fn the_plan_gives_the_side_icons_the_rows_and_never_drops_the_current_main_view() {
        // Plenty of room: everything.
        assert_eq!(
            Plan::new(20, 5, 3, 1),
            Plan {
                side_rows: 5,
                gap: 1,
                main: vec![0, 1, 2]
            }
        );
        // Just enough: the side icons and the current main icon, no blank row and no other main icon.
        assert_eq!(
            Plan::new(6, 5, 3, 1),
            Plan {
                side_rows: 5,
                gap: 0,
                main: vec![1]
            }
        );
        // Too short: the current main icon keeps its row, the side icons lose the trailing ones.
        assert_eq!(
            Plan::new(3, 5, 3, 2),
            Plan {
                side_rows: 2,
                gap: 0,
                main: vec![2]
            }
        );
        // No main views at all: the rail is exactly the side views.
        assert_eq!(
            Plan::new(2, 5, 0, 0),
            Plan {
                side_rows: 2,
                gap: 0,
                main: vec![]
            }
        );
    }

    #[test]
    fn dot_pulses_with_motion_and_is_still_with_low_motion() {
        let dim = |ms, low| {
            draw_at(IconMode::Unicode, 8, 0, ms, low).0[(2, 2)]
                .modifier
                .contains(Modifier::DIM)
        };
        assert!(!dim(0, false));
        assert!(dim(800, false));
        assert!(!dim(800, true));
    }
}
