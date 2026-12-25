//! The todo widget, drawn like Node's `extensions/todo` widget: a blank row, the title `Todo done/total`, then a window
//! of up to [`MAX_ITEMS`] items that starts at the open item (done items above it are struck through), and a "more"
//! line counting the rest. A list whose items are all done is the title with "all done". The host sends [`lines`] as a
//! keyed widget (`UiRequest::SetWidget`, placement above the editor) after each todo call, and removes it when
//! [`lines`] is `None`: the list is empty.

use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use spidair_todo::{TodoItem, TodoState, TodoStatus};

use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::theme::{Theme, Token};

/// Most item rows drawn (Node's collapsed widget); the rest are counted on a "more" line.
const MAX_ITEMS: usize = 6;

/// The widget key the host uses (`UiRequest::SetWidget`).
pub const WIDGET_KEY: &str = "spidair-todo";

fn glyph(status: TodoStatus, icons: IconMode) -> &'static str {
    let g = glyphs(icons);
    match status {
        TodoStatus::Pending => g.pending,
        TodoStatus::InProgress => g.in_progress,
        TodoStatus::Done => g.done,
        TodoStatus::Blocked => g.blocked,
    }
}

fn item_line(t: &TodoItem, theme: &Theme, icons: IconMode) -> Line<'static> {
    let (glyph_token, text_token) = match t.status {
        TodoStatus::Done => (Token::Success, Token::Dim),
        TodoStatus::InProgress => (Token::Accent, Token::Text),
        TodoStatus::Blocked => (Token::Muted, Token::Muted),
        TodoStatus::Pending => (Token::Dim, Token::Muted),
    };
    let mut text = theme.fg(text_token);
    if t.status == TodoStatus::Done {
        text = text.add_modifier(Modifier::CROSSED_OUT);
    }
    Line::from(vec![
        Span::styled(format!("  {} ", glyph(t.status, icons)), theme.fg(glyph_token)),
        Span::styled(t.text.clone(), text),
    ])
}

/// The window of items shown: [`MAX_ITEMS`] from one row above the first open item (or the end of the list).
fn window(items: &[TodoItem]) -> &[TodoItem] {
    if items.len() <= MAX_ITEMS {
        return items;
    }
    let first_open = items.iter().position(|t| t.status != TodoStatus::Done).unwrap_or(0);
    let start = first_open.saturating_sub(1).min(items.len() - MAX_ITEMS);
    &items[start..start + MAX_ITEMS]
}

/// The widget lines for `state`, or `None` when the list is empty (the widget is then removed).
pub fn lines(state: &TodoState, theme: &Theme, icons: IconMode) -> Option<Vec<Line<'static>>> {
    if state.items.is_empty() {
        return None;
    }
    let (done, total) = state.counts();
    let all_done = done == total;
    let mut title = vec![
        Span::styled("Todo ", theme.fg(Token::Accent)),
        Span::styled(
            format!("{done}/{total}"),
            theme.fg(if all_done { Token::Success } else { Token::Muted }),
        ),
    ];
    if all_done {
        title.push(Span::styled("  all done", theme.fg(Token::Success)));
        return Some(vec![Line::raw(""), Line::from(title)]);
    }
    let mut rows = vec![Line::raw(""), Line::from(title)];
    let shown = window(&state.items);
    rows.extend(shown.iter().map(|t| item_line(t, theme, icons)));
    let hidden = state.items.len() - shown.len();
    if hidden > 0 {
        rows.push(Line::styled(
            format!("  … {hidden} more (/todo to see all)"),
            theme.fg(Token::Dim),
        ));
    }
    Some(rows)
}

/// The Todo tab's lines for `state` at `width` columns, or `None` for an empty list: the title, then every item (no
/// window, no "more" line: the tab scrolls), each word-wrapped to the width with its continuation rows indented under
/// the item's text, so a long item stays readable in a narrow column instead of being cut at the edge.
pub fn panel_lines(state: &TodoState, theme: &Theme, width: u16, icons: IconMode) -> Option<Vec<Line<'static>>> {
    if state.items.is_empty() {
        return None;
    }
    // The title row of the widget (`Todo done/total`, plus "all done"): row 1 after the leading blank row.
    let mut rows: Vec<Line<'static>> = lines(state, theme, icons)?.into_iter().skip(1).take(1).collect();
    let width = usize::from(width).max(8);
    for item in &state.items {
        let line = item_line(item, theme, icons);
        // The item text wraps at the width minus the 4-column glyph prefix; continuation rows get that indent.
        let mut wrapped = crate::text::wrap(&line, width.saturating_sub(INDENT).max(4)).into_iter();
        if let Some(first) = wrapped.next() {
            rows.push(first);
        }
        for cont in wrapped {
            let mut spans = vec![Span::raw(" ".repeat(INDENT))];
            spans.extend(cont.spans);
            rows.push(Line::from(spans));
        }
    }
    Some(rows)
}

/// Columns of an item row's glyph prefix (`"  ○ "`), the indent of its continuation rows in [`panel_lines`].
const INDENT: usize = 4;

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use spidair_todo::{Action, NewItem, TodoParams};

    use super::*;

    fn state_with(items: &[(&str, TodoStatus)]) -> TodoState {
        let items = items
            .iter()
            .map(|(text, status)| NewItem {
                text: (*text).into(),
                status: Some(*status),
            })
            .collect();
        let p = TodoParams {
            action: Action::Set,
            items: Some(items),
            id: None,
            text: None,
            status: None,
        };
        spidair_todo::TodoStore::default().apply(&p).state
    }

    /// The text of each drawn line, drawn the way the app draws the widget (one column of padding).
    fn drawn(rows: &[Line<'static>]) -> Vec<String> {
        let area = Rect::new(0, 0, 40, u16::try_from(rows.len()).unwrap_or(0));
        let mut buf = Buffer::empty(area);
        for (line, y) in rows.iter().zip(area.top()..area.bottom()) {
            buf.set_line(area.x, y, line, area.width);
        }
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn draws_the_window_with_done_items_struck_and_a_blank_top_row() {
        let state = state_with(&[
            ("write tests", TodoStatus::Done),
            ("ship it", TodoStatus::InProgress),
            ("ask about the key", TodoStatus::Blocked),
            ("docs", TodoStatus::Pending),
        ]);
        let rows = lines(&state, &Theme::default(), IconMode::Nerd).unwrap_or_default();
        assert_eq!(
            drawn(&rows),
            [
                "",
                "Todo 1/4",
                "  ✓ write tests",
                "  ◐ ship it",
                "  ⊘ ask about the key",
                "  ○ docs"
            ]
        );
    }

    #[test]
    fn done_items_are_struck_through() {
        let state = state_with(&[("a", TodoStatus::Done), ("b", TodoStatus::Pending)]);
        let rows = lines(&state, &Theme::default(), IconMode::Nerd).unwrap_or_default();
        let modifier = |row: &Line<'static>, i: usize| row.spans[i].style.add_modifier.contains(Modifier::CROSSED_OUT);
        assert!(modifier(&rows[2], 1));
        assert!(!modifier(&rows[3], 1));
    }

    #[test]
    fn is_none_when_the_list_is_empty_and_all_done_is_one_title_line() {
        let theme = Theme::default();
        assert!(lines(&TodoState::default(), &theme, IconMode::Nerd).is_none());
        let done = lines(&state_with(&[("a", TodoStatus::Done)]), &theme, IconMode::Nerd).unwrap_or_default();
        assert_eq!(drawn(&done), ["", "Todo 1/1  all done"]);
    }

    #[test]
    fn windows_from_one_row_above_the_open_item_and_counts_the_rest() {
        let items: Vec<(String, TodoStatus)> = (1..=9)
            .map(|i| {
                (
                    format!("step {i}"),
                    if i <= 3 {
                        TodoStatus::Done
                    } else if i == 4 {
                        TodoStatus::InProgress
                    } else {
                        TodoStatus::Pending
                    },
                )
            })
            .collect();
        let refs: Vec<(&str, TodoStatus)> = items.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        let rows = lines(&state_with(&refs), &Theme::default(), IconMode::Nerd).unwrap_or_default();
        assert_eq!(rows.len(), 9);
        let text = drawn(&rows);
        assert_eq!(text[1], "Todo 3/9");
        assert_eq!(
            text[2..8],
            [
                "  ✓ step 3",
                "  ◐ step 4",
                "  ○ step 5",
                "  ○ step 6",
                "  ○ step 7",
                "  ○ step 8"
            ]
        );
        assert_eq!(text[8], "  … 3 more (/todo to see all)");
    }

    #[test]
    fn pending_list_starts_at_the_top_and_caps_at_six_items() {
        let items: Vec<(String, TodoStatus)> = (1..=9).map(|i| (format!("step {i}"), TodoStatus::Pending)).collect();
        let refs: Vec<(&str, TodoStatus)> = items.iter().map(|(t, s)| (t.as_str(), *s)).collect();
        let text = drawn(&lines(&state_with(&refs), &Theme::default(), IconMode::Nerd).unwrap_or_default());
        assert_eq!(text[1], "Todo 0/9");
        assert_eq!(text[2], "  ○ step 1");
        assert_eq!(text[8], "  … 3 more (/todo to see all)");
    }

    #[test]
    fn the_tab_lists_every_item_wrapped_to_its_width() {
        let long = "SWITCH: final release build, install, dry run on the session copy, live restart, hand over";
        let mut items: Vec<(&str, TodoStatus)> = (0..9).map(|_| ("short", TodoStatus::Pending)).collect();
        items.push((long, TodoStatus::InProgress));
        let rows = panel_lines(&state_with(&items), &Theme::default(), 30, IconMode::Nerd).unwrap_or_default();
        let text: Vec<String> = rows
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        assert!(text[0].starts_with("Todo 0/10"), "{text:?}");
        assert!(
            !text.iter().any(|t| t.contains("more")),
            "no window and no 'more' line in the tab: {text:?}"
        );
        assert_eq!(
            text.iter().filter(|t| t.contains("short")).count(),
            9,
            "every item is listed"
        );
        for t in &text {
            assert!(crate::text::width(t) <= 30, "row wider than the tab: {t:?}");
        }
        let at = text.iter().position(|t| t.contains("SWITCH:")).expect("the long item");
        assert!(text.len() > at + 1, "the long item wraps: {text:?}");
        assert!(
            text[at + 1].starts_with("    ") && !text[at + 1].trim().is_empty(),
            "continuation indented: {text:?}"
        );
        assert!(
            text[at..].join(" ").contains("hand over"),
            "nothing is cut off: {text:?}"
        );
    }
}
