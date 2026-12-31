//! The preview box of a focused option (rpiv's `PreviewBlockRenderer`): the preview as monospace lines in a border.

use ratatui::text::{Line, Span};

use crate::text;
use crate::theme::{Theme, Token};

/// Most preview rows shown; the rest is counted in the box's bottom border.
const MAX_PREVIEW_ROWS: usize = 12;
const NO_PREVIEW: &str = "No preview available";

/// The preview box `width` columns wide: a border, the preview's markdown source as monospace lines (fence markers
/// dropped), and a bottom border that counts the lines not shown.
pub(super) fn preview_box(preview: Option<&str>, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let border = theme.fg(Token::Muted);
    let inner = width.saturating_sub(4).max(1);
    let body: Vec<Line<'static>> = match preview {
        Some(text) => text
            .lines()
            .filter(|l| !l.trim_start().starts_with("```"))
            .flat_map(|l| text::wrap(&Line::styled(l.to_owned(), theme.fg(Token::Text)), inner))
            .collect(),
        None => vec![Line::styled(NO_PREVIEW.to_owned(), theme.fg(Token::Dim))],
    };
    let hidden = body.len().saturating_sub(MAX_PREVIEW_ROWS);
    let mut out = vec![Line::styled(
        format!("┌{}┐", "─".repeat(width.saturating_sub(2))),
        border,
    )];
    for line in body.into_iter().take(MAX_PREVIEW_ROWS) {
        let fill = inner.saturating_sub(line.width());
        let mut spans = vec![Span::styled("│ ", border)];
        spans.extend(line.spans);
        spans.push(Span::raw(" ".repeat(fill)));
        spans.push(Span::styled(" │", border));
        out.push(Line::from(spans));
    }
    let bottom = if hidden > 0 {
        let note = format!("─ {hidden} lines hidden ─");
        let fill = width.saturating_sub(2 + text::width(&note));
        format!("└{note}{}┘", "─".repeat(fill))
    } else {
        format!("└{}┘", "─".repeat(width.saturating_sub(2)))
    };
    out.push(text::clip(&Line::styled(bottom, border), width));
    out
}
