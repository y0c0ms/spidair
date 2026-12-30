//! A tool call and its result as one box (port of Node's `extensions/view-mode/card.ts`): a top border with the call
//! header in it, the body rows between `│` sides, and a bottom border that is always drawn (a running call's live
//! state is its label). The border takes the state colour. Lines are cut, never wrapped, so the right border stays
//! straight.

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::text;

/// The narrowest box (Node's `CARD_MIN_WIDTH`): below it the box takes the whole width, with no margin column.
pub(super) const CARD_MIN_WIDTH: usize = 24;

/// The width of a line in columns.
pub(super) fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|s| text::width(&s.content)).sum()
}

/// The columns of a row inside a box `width` columns wide.
pub(super) fn inner_width(width: usize) -> usize {
    let pad = usize::from(width > CARD_MIN_WIDTH);
    width.saturating_sub(pad).max(4).saturating_sub(4).max(1)
}

/// `line` cut to `inner` columns, then padded with spaces to exactly `inner`.
fn fit(line: &Line<'_>, inner: usize) -> Line<'static> {
    let mut cut = text::truncate(line, inner, "…");
    let pad = inner.saturating_sub(line_width(&cut));
    cut.spans.push(Span::raw(" ".repeat(pad)));
    cut
}

/// A box `width` columns wide: `header` (when there is one) in the top border, then `rows`, then the bottom border with
/// `label` in it (when there is one), in the label's own colours. The box is indented one column, except when it is narrow.
pub(super) fn card(
    header: Option<Line<'static>>,
    rows: Vec<Line<'static>>,
    label: Option<Line<'static>>,
    border: Style,
    width: usize,
) -> Vec<Line<'static>> {
    let pad = usize::from(width > CARD_MIN_WIDTH);
    let w = width.saturating_sub(pad).max(4);
    let inner = w.saturating_sub(4).max(1);
    let edge = |s: String| Span::styled(s, border);
    let mut out = Vec::new();
    if let Some(head) = header {
        let head = text::truncate(&head, w.saturating_sub(6), "…");
        let fill = w.saturating_sub(5 + line_width(&head));
        let mut spans = vec![Span::raw(" ".repeat(pad)), edge("╭─".into()), Span::raw(" ")];
        spans.extend(head.spans);
        spans.push(Span::raw(" "));
        spans.push(edge(format!("{}╮", "─".repeat(fill))));
        out.push(Line::from(spans));
    }
    for row in rows {
        let mut spans = vec![Span::raw(" ".repeat(pad)), edge("│".into()), Span::raw(" ")];
        spans.extend(fit(&row, inner).spans);
        spans.push(Span::raw(" "));
        spans.push(edge("│".into()));
        out.push(Line::from(spans));
    }
    let bottom = match label {
        Some(label) => {
            let label = text::truncate(&label, w.saturating_sub(6), "…");
            let fill = w.saturating_sub(5 + line_width(&label));
            let mut spans = vec![Span::raw(" ".repeat(pad)), edge("╰─".into()), Span::raw(" ")];
            spans.extend(label.spans);
            spans.push(Span::raw(" "));
            spans.push(edge(format!("{}╯", "─".repeat(fill))));
            spans
        }
        None => vec![
            Span::raw(" ".repeat(pad)),
            edge(format!("╰{}╯", "─".repeat(w.saturating_sub(2)))),
        ],
    };
    out.push(Line::from(bottom));
    out
}

#[cfg(test)]
mod tests {
    use ratatui::style::Color;

    use super::*;

    fn plain(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    // Port of modes.test.ts: "a card row with CRLF output or tabs keeps both borders in place".
    #[test]
    fn a_card_row_with_crlf_output_or_tabs_keeps_both_borders_in_place() {
        let rows = vec![
            text::ansi_line("apiVersion: apps/v1\r"),
            text::ansi_line("\tkind: Deployment\r"),
            text::ansi_line("ok"),
        ];
        let out = plain(&card(None, rows, None, Style::new(), 60));
        for l in &out {
            assert!(!l.contains(['\r', '\t']), "{l:?}");
            assert_eq!(text::width(l), 60, "{l:?}");
        }
        assert!(
            out[0].starts_with(" │ apiVersion: apps/v1") && out[0].ends_with(" │"),
            "{:?}",
            out[0]
        );
        assert!(
            out[1].starts_with(" │    ") && out[1].contains("kind: Deployment") && out[1].ends_with(" │"),
            "{:?}",
            out[1]
        );
        assert!(out[3].starts_with(" ╰") && out[3].ends_with("╯"));
    }

    #[test]
    fn the_header_sits_in_the_top_border_and_the_border_takes_the_colour() {
        let border = Style::new().fg(Color::Red);
        let out = card(Some(Line::raw("● bash  $ ls")), vec![Line::raw("a")], None, border, 40);
        let top = plain(&out[..1]);
        assert_eq!(top[0], format!(" ╭─ ● bash  $ ls {}╮", "─".repeat(22)));
        assert_eq!(out[0].spans[1].style, border);
        assert_eq!(out.len(), 3);
    }

    #[test]
    fn the_bottom_border_carries_the_label_and_closes_the_box_at_its_width() {
        let out = plain(&card(
            Some(Line::raw("● bash  $ npm test")),
            vec![Line::raw("a")],
            Some(Line::raw("running 12s · ctrl+o to expand")),
            Style::new(),
            40,
        ));
        assert_eq!(out.len(), 3, "{out:?}");
        assert_eq!(
            out[2],
            format!(" ╰─ running 12s · ctrl+o to expand {}╯", "─".repeat(4)),
            "{out:?}"
        );
        assert!(out.iter().all(|l| text::width(l) == 40), "{out:?}");
        let narrow = plain(&card(
            None,
            vec![],
            Some(Line::raw("running 12s · ctrl+o to expand")),
            Style::new(),
            24,
        ));
        assert_eq!(narrow[0].chars().count(), 24, "{narrow:?}");
        assert!(
            narrow[0].starts_with("╰─ running") && narrow[0].ends_with("─╯"),
            "{narrow:?}"
        );
    }
}
