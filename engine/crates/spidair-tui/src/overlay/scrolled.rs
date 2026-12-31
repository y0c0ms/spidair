//! A panel's lines in a body that may not hold them all: wrapped to the width, the window on the cursor's line, moved on
//! by Page Up and Page Down, and the panel's notice kept on the last rows whatever the window shows.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;

/// How far one Page Up or Page Down moves.
pub(super) const PAGE: isize = 5;
/// The row under a window that has more below it.
const MORE: &str = "  ↓ more · page down";

/// Draws `lines` (the flag marks the cursor's) and `notice` into `area`. `scroll` is the rows paged away from the
/// cursor's window; it is kept within the lines there are.
pub(super) fn draw(
    area: Rect,
    buf: &mut Buffer,
    lines: &[(Line<'static>, bool)],
    notice: Option<&Line<'static>>,
    scroll: &mut isize,
) {
    let width = usize::from(area.width).max(1);
    let notice: Vec<Line<'static>> = notice.into_iter().flat_map(|line| indented(line, width)).collect();
    let mut body = Vec::new();
    let mut cursor = 0;
    for (line, on) in lines {
        if *on {
            cursor = body.len();
        }
        body.extend(indented(line, width));
    }
    let mut rows = usize::from(area.height).saturating_sub(notice.len());
    let cut = body.len() > rows;
    // One row says that there is more.
    rows = rows.saturating_sub(usize::from(cut));
    let follow = (cursor + 1).saturating_sub(rows);
    let top = follow
        .saturating_add_signed(*scroll)
        .min(body.len().saturating_sub(rows));
    *scroll = top.cast_signed() - follow.cast_signed();
    let more = cut.then(|| Line::raw(if top + rows < body.len() { MORE } else { "" }));
    let shown = body.into_iter().skip(top).take(rows).chain(more).chain(notice);
    for (y, line) in (area.y..area.bottom()).zip(shown) {
        buf.set_line(area.x, y, &line, area.width);
    }
}

/// `line` wrapped to `width`, the rows after the first under its indent.
fn indented(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let text = line.to_string();
    let indent = (text.len() - text.trim_start_matches(' ').len()).min(width / 2);
    let mut rows = crate::text::wrap(line, width);
    if rows.len() < 2 || indent == 0 {
        return rows;
    }
    let rest = rows.split_off(1);
    let style = rest[0].spans.first().map_or(line.style, |span| span.style);
    let joined = rest.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ");
    let pad = " ".repeat(indent);
    let under = crate::text::wrap(&Line::styled(joined, style), width - indent);
    rows.extend(under.into_iter().map(|row| {
        let mut spans = vec![ratatui::text::Span::raw(pad.clone())];
        spans.extend(row.spans.into_iter().map(|span| span.patch_style(row.style)));
        Line::from(spans)
    }));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapped_line_stays_under_its_indent() {
        let shown = |line: &'static str, width| -> Vec<String> {
            indented(&Line::raw(line), width)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(shown("  one two three four", 10), ["  one two", "  three", "  four"]);
        assert_eq!(shown("  short", 10), ["  short"]);
        assert_eq!(shown("one two three", 8), ["one two", "three"]);
    }
}

#[cfg(test)]
mod draw_tests {
    use super::*;

    /// Twelve lines `l00` to `l11`, the cursor on `cursor`, drawn in `height` rows after paging `scroll`: the rows on
    /// screen, and the scroll as kept.
    fn drawn(cursor: usize, height: u16, scroll: isize, notice: Option<&'static str>) -> (Vec<String>, isize) {
        let lines: Vec<(Line<'static>, bool)> = (0..12).map(|i| (Line::raw(format!("l{i:02}")), i == cursor)).collect();
        let area = Rect::new(0, 0, 30, height);
        let mut buf = Buffer::empty(area);
        let mut scroll = scroll;
        draw(area, &mut buf, &lines, notice.map(Line::raw).as_ref(), &mut scroll);
        let row = |y| {
            (0..30)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        };
        ((0..height).map(row).collect(), scroll)
    }

    #[test]
    fn lines_that_fit_are_all_shown_with_no_mark() {
        let (rows, scroll) = drawn(0, 12, 0, None);
        assert_eq!((rows[0].as_str(), rows[11].as_str(), scroll), ("l00", "l11", 0));
    }

    #[test]
    fn the_window_follows_the_cursor_and_says_when_there_is_more() {
        assert_eq!(drawn(0, 4, 0, None).0, ["l00", "l01", "l02", MORE]);
        assert_eq!(drawn(7, 4, 0, None).0, ["l05", "l06", "l07", MORE]);
        assert_eq!(
            drawn(11, 4, 0, None).0,
            ["l09", "l10", "l11", ""],
            "nothing below the last"
        );
        assert_eq!(
            drawn(0, 5, 0, Some("done")).0,
            ["l00", "l01", "l02", MORE, "done"],
            "the notice stays"
        );
    }

    #[test]
    fn paging_moves_from_the_cursors_window_and_stops_at_the_ends() {
        assert_eq!(
            drawn(7, 4, 2, None),
            (vec!["l07".into(), "l08".into(), "l09".into(), MORE.into()], 2)
        );
        assert_eq!(drawn(7, 4, 50, None).0, ["l09", "l10", "l11", ""]);
        assert_eq!(drawn(7, 4, 50, None).1, 4, "kept to what there is");
        assert_eq!(drawn(7, 4, -50, None).1, -5);
        assert_eq!(drawn(7, 4, -50, None).0, ["l00", "l01", "l02", MORE]);
    }

    #[test]
    fn a_long_line_under_an_indent_keeps_it() {
        let shown: Vec<String> = indented(&Line::raw("  aaaa bbb cccc dddd"), 12)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            shown,
            ["  aaaa bbb", "  cccc dddd"],
            "the rows under are as wide as the indent leaves"
        );
    }
}
