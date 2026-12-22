//! The Board's drawing: the rows as bands of cards, each band a label and its cards, and the details of an open card or
//! question. A card is four lines: its top border, its title (with the status dot), its summary and its bottom border.
//! The selected card is a solid fill: half and quarter blocks put its edge on the outline's centre line, and the ASCII
//! tier uses reverse video.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::card::{Card, Row};
use super::{BoardView, Cursor, Hit, Item};
use crate::panel::side::RenderCtx;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::Token;
use spidair_session::Question;

/// The label column's width, with its gap.
const LABEL_W: u16 = 13;
/// A card's width and height (its border included).
const CARD_W: u16 = 24;
const CARD_H: u16 = 4;
/// The gap between two cards of a row.
const GAP: u16 = 1;

/// What a card shows: its title and summary, and its status dot.
struct Face {
    title: String,
    summary: String,
    mark: Token,
    /// The dot is filled (a card that is working or ready) or open (idle, waiting).
    filled: bool,
}

/// Draws the Board into `area`: the details when an item is open, else the rows.
pub(super) fn draw(view: &mut BoardView, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    view.hits.clear();
    // A panel too short for one card and the notice's line draws nothing: no card is cut in half.
    if area.width == 0 || area.height < CARD_H + 1 {
        return;
    }
    if view.details_open() {
        draw_details(view, area, buf, cx);
    } else {
        draw_rows(view, area, buf, cx);
    }
}

/// The rows: as many bands as fit, scrolled so the cursor's row shows, and each row scrolled so the cursor's card does.
fn draw_rows(view: &mut BoardView, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let bands = usize::from(area.height / CARD_H).max(1);
    let per_row = usize::from(area.width.saturating_sub(LABEL_W) / (CARD_W + GAP)).max(1);
    let cursor = view.cursor();
    if cursor.row < view.band_top {
        view.band_top = cursor.row;
    }
    if cursor.row >= view.band_top + bands {
        view.band_top = cursor.row + 1 - bands;
    }
    view.band_top = view.band_top.min(Row::ALL.len().saturating_sub(bands));
    let lens: Vec<usize> = Row::ALL.iter().map(|row| view.row_items(*row).len()).collect();
    for (row, len) in lens.into_iter().enumerate() {
        let scroll = &mut view.scroll[row];
        if row == cursor.row {
            if cursor.index < *scroll {
                *scroll = cursor.index;
            }
            if cursor.index >= *scroll + per_row {
                *scroll = cursor.index + 1 - per_row;
            }
        }
        *scroll = (*scroll).min(len.saturating_sub(per_row));
    }
    let first = view.band_top;
    for (band, row) in (first..Row::ALL.len()).take(bands).enumerate() {
        let band_area = Rect {
            x: area.x,
            y: area.y + u16::try_from(band).unwrap_or(0) * CARD_H,
            width: area.width,
            height: CARD_H,
        };
        draw_band(view, row, band_area, per_row, buf, cx);
    }
}

/// One row: its label on the left, then its cards from the row's scroll.
fn draw_band(view: &mut BoardView, row: usize, area: Rect, per_row: usize, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let items = view.row_items(Row::ALL[row]);
    let start = view.scroll[row].min(items.len().saturating_sub(per_row));
    let end = (start + per_row).min(items.len());
    let selected_row = view.cursor().row == row;
    let label_style = if selected_row {
        cx.theme.fg(Token::Accent)
    } else {
        cx.theme.fg(Token::Text)
    };
    let label = Row::ALL[row].label();
    let label_w = LABEL_W.min(area.width).saturating_sub(1);
    buf.set_line(
        area.x,
        area.y + 1,
        &Line::styled(
            fit(label, usize::from(label_w)),
            label_style.add_modifier(Modifier::BOLD),
        ),
        label_w,
    );
    let mut count = String::new();
    if start > 0 {
        count.push_str("‹ ");
    }
    count.push_str(&items.len().to_string());
    if end < items.len() {
        count.push_str(" ›");
    }
    buf.set_line(
        area.x,
        area.y + 2,
        &Line::styled(fit(&count, usize::from(label_w)), cx.theme.fg(Token::Dim)),
        label_w,
    );
    for (k, item) in items[start..end].iter().enumerate() {
        let x = area.x + LABEL_W + u16::try_from(k).unwrap_or(0) * (CARD_W + GAP);
        if x >= area.x + area.width {
            break;
        }
        let rect = Rect {
            x,
            y: area.y,
            width: CARD_W.min(area.x + area.width - x),
            height: CARD_H,
        };
        let index = start + k;
        let selected = view.cursor() == Cursor { row, index };
        let face = face(view, *item);
        draw_card(&face, rect, selected, cx, buf);
        view.hits.push(Hit {
            area: rect,
            cursor: Cursor { row, index },
        });
    }
}

/// What a row item shows: a question its text and its options; a card its title and summary.
fn face(view: &BoardView, item: Item) -> Face {
    match item {
        Item::Question(i) => {
            let q = &view.questions()[i];
            let summary = if q.options.is_empty() {
                "free text: open to write".to_owned()
            } else {
                format!(
                    "{} options, default {}",
                    q.options.len(),
                    q.default.as_deref().unwrap_or("none")
                )
            };
            Face {
                title: q.text.clone(),
                summary,
                mark: Token::Warning,
                filled: false,
            }
        }
        Item::Card(i) => {
            let card = &view.cards()[i];
            let (mark, filled) = match card.row {
                Row::NeedsYou => (Token::Warning, false),
                Row::InProgress | Row::Review | Row::Done => (Token::Success, true),
                Row::Backlog | Row::Proposed | Row::Approved => (Token::Dim, false),
            };
            let summary = if card.unsaved {
                format!("unsaved · {}", card.summary)
            } else {
                card.summary.clone()
            };
            Face {
                title: card.title.clone(),
                summary,
                mark,
                filled,
            }
        }
    }
}

/// The card's four lines, drawn in `rect` (clipped to its width).
fn draw_card(face: &Face, rect: Rect, selected: bool, cx: &RenderCtx<'_>, buf: &mut Buffer) {
    let w = usize::from(rect.width);
    if w < 4 {
        return;
    }
    let inner = w - 2;
    let ascii = cx.icons == IconMode::Ascii;
    let filled_block = selected && !ascii;
    let (rule_top, rule_bottom) = card_rules(ascii, filled_block, inner);
    let outline = if filled_block {
        cx.theme.fg(Token::Accent)
    } else if selected {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        cx.theme.fg(Token::Border)
    };
    let fill = if filled_block {
        cx.theme.bg(Token::Accent)
    } else if selected {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    };
    let (edge_l, edge_r) = match (filled_block, ascii) {
        (true, _) => ("▐", "▌"),
        (false, true) => ("|", "|"),
        (false, false) => ("│", "│"),
    };
    let edge_style = if filled_block {
        cx.theme.fg(Token::Accent)
    } else {
        outline
    };
    let dot = match (ascii, face.filled) {
        (true, true) => "*",
        (true, false) => "o",
        (false, true) => "●",
        (false, false) => "○",
    };
    let title_text = pad(&format!(" {dot} {}", fit(&face.title, inner.saturating_sub(3))), inner);
    let summary_text = pad(&format!("   {}", fit(&face.summary, inner.saturating_sub(3))), inner);
    let mark_style = if selected { fill } else { cx.theme.fg(face.mark) };
    let summary_style = if selected { fill } else { cx.theme.fg(Token::Dim) };
    let text_style = if selected {
        fill.add_modifier(Modifier::BOLD)
    } else {
        fill
    };
    buf.set_line(rect.x, rect.y, &Line::styled(fit(&rule_top, w), outline), rect.width);
    // Line one: the dot (three cells with its spaces) in its own colour, the title in the text style.
    let dot_part: String = title_text.chars().take(3).collect();
    let title_part: String = title_text.chars().skip(3).collect();
    let one = Line::from(vec![
        Span::styled(edge_l, edge_style),
        Span::styled(dot_part, mark_style),
        Span::styled(title_part, text_style),
        Span::styled(edge_r, edge_style),
    ]);
    buf.set_line(rect.x, rect.y + 1, &one, rect.width);
    let two = Line::from(vec![
        Span::styled(edge_l, edge_style),
        Span::styled(summary_text, summary_style),
        Span::styled(edge_r, edge_style),
    ]);
    buf.set_line(rect.x, rect.y + 2, &two, rect.width);
    buf.set_line(
        rect.x,
        rect.y + 3,
        &Line::styled(fit(&rule_bottom, w), outline),
        rect.width,
    );
}

/// A card's top and bottom rules: the outline, or the half-block fill's edges when the card is selected on a Unicode
/// screen (the fill's edge sits on the outline's centre line, with quarter blocks at the corners).
fn card_rules(ascii: bool, filled_block: bool, inner: usize) -> (String, String) {
    if filled_block {
        return (format!("▗{}▖", "▄".repeat(inner)), format!("▝{}▘", "▀".repeat(inner)));
    }
    let (top, bottom, h, right, left_corner) = if ascii {
        ("+", "+", "-", "+", "+")
    } else {
        ("┌", "└", "─", "┐", "┘")
    };
    (
        format!("{top}{}{right}", h.repeat(inner)),
        format!("{bottom}{}{left_corner}", h.repeat(inner)),
    )
}

/// The details of the open card or question, in `area`, from the details' scroll.
fn draw_details(view: &mut BoardView, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let width = usize::from(area.width);
    let (lines, hint) = if let Some(q) = view.open_question() {
        question_details(q, view.pick, view.typing.as_deref(), width, cx)
    } else if let Some(card) = view.open_card() {
        (card_details(card, width, cx), "↑↓ scroll · esc back")
    } else {
        (Vec::new(), "esc back")
    };
    let body = usize::from(area.height).saturating_sub(1);
    let top = view.detail_top.min(lines.len().saturating_sub(body));
    view.detail_top = top;
    for (i, line) in lines.iter().skip(top).take(body).enumerate() {
        let y = area.y + u16::try_from(i).unwrap_or(0);
        buf.set_line(area.x, y, line, area.width);
    }
    let foot = area.y + area.height - 1;
    buf.set_line(
        area.x,
        foot,
        &Line::styled(fit(hint, width), cx.theme.fg(Token::Dim)),
        area.width,
    );
}

/// The lines of an open question: its text, its options (the pick marked, the recommended and the default named), a
/// free answer being written, and the keys that answer it.
fn question_details(
    q: &Question,
    pick: usize,
    typing: Option<&str>,
    width: usize,
    cx: &RenderCtx<'_>,
) -> (Vec<Line<'static>>, &'static str) {
    let head = cx.theme.fg(Token::Text).add_modifier(Modifier::BOLD);
    let dim = cx.theme.fg(Token::Dim);
    let mut lines = vec![Line::styled(
        "Needs you · a question",
        cx.theme.fg(Token::Warning).add_modifier(Modifier::BOLD),
    )];
    lines.extend(wrap(&q.text, width).into_iter().map(|part| Line::styled(part, head)));
    lines.push(Line::raw(""));
    for (i, option) in q.options.iter().enumerate() {
        let ascii = cx.icons == IconMode::Ascii;
        let marker = match (i == pick, ascii) {
            (true, true) => "(*)",
            (false, true) => "( )",
            (true, false) => "●",
            (false, false) => "○",
        };
        let mut text = format!("{marker} {option}");
        if q.recommended.as_deref() == Some(option.as_str()) {
            text.push_str(" (recommended)");
        }
        if q.default.as_deref() == Some(option.as_str()) {
            text.push_str(" (default)");
        }
        let style = if i == pick { head } else { cx.theme.fg(Token::Text) };
        lines.push(Line::styled(fit(&text, width), style));
    }
    if q.options.is_empty() {
        lines.push(Line::styled("free text: write the answer with e", dim));
    }
    if let Some(text) = typing {
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            fit(&format!("answer: {text}_"), width),
            cx.theme.fg(Token::Accent),
        ));
    }
    lines.push(Line::raw(""));
    let hint = if typing.is_some() {
        "enter send · esc drop"
    } else {
        "enter send · ←→ pick · e write · d dismiss · esc back"
    };
    (lines, hint)
}

/// The lines of an open card: its title, its row and branch, its summary, its history and its answers.
fn card_details(card: &Card, width: usize, cx: &RenderCtx<'_>) -> Vec<Line<'static>> {
    let head = cx.theme.fg(Token::Text).add_modifier(Modifier::BOLD);
    let dim = cx.theme.fg(Token::Dim);
    let text = cx.theme.fg(Token::Text);
    let mut meta = vec![card.row.label().to_owned()];
    meta.extend(card.branch.clone());
    meta.extend(card.release.as_ref().map(|r| format!("release {r}")));
    if card.unsaved {
        meta.push("unsaved".to_owned());
    }
    let mut lines = vec![Line::styled(card.title.clone(), head)];
    lines.push(Line::styled(fit(&meta.join(" · "), width), dim));
    lines.extend(
        wrap(&card.summary, width)
            .into_iter()
            .map(|part| Line::styled(part, text)),
    );
    lines.push(Line::raw(""));
    section(&mut lines, "History", &card.history, "none yet", width, cx);
    lines.push(Line::raw(""));
    section(&mut lines, "Answers", &card.answers, "none", width, cx);
    lines.push(Line::raw(""));
    lines.push(Line::styled(
        fit(&format!("{}/{}.md", super::CHANGES_DIR, card.id), width),
        dim,
    ));
    lines
}

/// A heading and its entries (each wrapped, with a `· `), or `empty` when there are none.
fn section(
    lines: &mut Vec<Line<'static>>,
    heading: &'static str,
    entries: &[String],
    empty: &'static str,
    width: usize,
    cx: &RenderCtx<'_>,
) {
    lines.push(Line::styled(
        heading,
        cx.theme.fg(Token::Text).add_modifier(Modifier::BOLD),
    ));
    if entries.is_empty() {
        lines.push(Line::styled(empty, cx.theme.fg(Token::Dim)));
    }
    for entry in entries {
        lines.extend(
            wrap(&format!("· {entry}"), width)
                .into_iter()
                .map(|part| Line::styled(part, cx.theme.fg(Token::Text))),
        );
    }
}

/// `s` cut to `cols` columns, with a trailing `…` when it does not fit.
fn fit(s: &str, cols: usize) -> String {
    if UnicodeWidthStr::width(s) <= cols {
        return s.to_owned();
    }
    if cols == 0 {
        return String::new();
    }
    format!("{}…", text::prefix_within(s, cols - 1))
}

/// `s` padded with spaces to `cols` columns (cut when it is longer).
fn pad(s: &str, cols: usize) -> String {
    let cut = fit(s, cols);
    let fill = cols.saturating_sub(UnicodeWidthStr::width(cut.as_str()));
    format!("{cut}{}", " ".repeat(fill))
}

/// `s` split into lines of at most `cols` columns, at its spaces (a word longer than a line is cut).
fn wrap(s: &str, cols: usize) -> Vec<String> {
    if cols == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in s.split_whitespace() {
        let mut word = word.to_owned();
        if !current.is_empty()
            && UnicodeWidthStr::width(current.as_str()) + 1 + UnicodeWidthStr::width(word.as_str()) > cols
        {
            lines.push(std::mem::take(&mut current));
        }
        while UnicodeWidthStr::width(word.as_str()) > cols {
            let head = text::prefix_within(&word, cols).to_owned();
            let rest: String = word.chars().skip(head.chars().count()).collect();
            if head.is_empty() {
                break;
            }
            lines.push(head);
            word = rest;
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(&word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}
