//! The Board's drawing: the rows as bands of cards, each band a label and its cards, and the details of an open card. A
//! card is four lines: its top border, its title (with the status dot), its summary and its bottom border.
//! The selected card is a solid fill: half and quarter blocks put its edge on the outline's centre line, and the ASCII
//! tier uses reverse video. While a card is dragged, its row's label is lit where it would drop, with a `Move here` box
//! where the row has room, and the card itself is drawn faint. Under the rows are the scrollbar (when a row does not fit)
//! and the line that says what a drag or the last move does.

use std::ops::Range;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::card::{Card, Row};
use super::{Bar, BoardView, Cursor, Drag, Hit};
use crate::panel::side::RenderCtx;
use crate::prompt_frame::icons::IconMode;
use crate::text;
use crate::theme::Token;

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

/// Draws the Board into `area`: the details when a card is open, else the rows.
pub(super) fn draw(view: &mut BoardView, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    view.hits.clear();
    view.bands.clear();
    view.bar = None;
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
    let per_row = usize::from(area.width.saturating_sub(LABEL_W) / (CARD_W + GAP)).max(1);
    let lens: Vec<usize> = Row::ALL.iter().map(|row| view.row_items(*row).len()).collect();
    // A row that does not fit takes a line for the scrollbar; a Board with cards takes the last line to say what the
    // mouse does, when the panel has both a card's lines and one to spare.
    let overflows = lens.iter().any(|len| *len > per_row);
    let empty = view.cards().is_empty();
    let status = !empty && area.height > CARD_H + 1;
    let foot = u16::from(overflows) + u16::from(status);
    let bands = usize::from((area.height - foot) / CARD_H).max(1);
    let cursor = view.cursor();
    if view.shape != (per_row, bands) {
        view.shape = (per_row, bands);
        view.follow = true;
    }
    if view.follow {
        if cursor.row < view.band_top {
            view.band_top = cursor.row;
        }
        if cursor.row >= view.band_top + bands {
            view.band_top = cursor.row + 1 - bands;
        }
    }
    view.band_top = view.band_top.min(Row::ALL.len().saturating_sub(bands));
    for (row, len) in lens.iter().copied().enumerate() {
        let scroll = &mut view.scroll[row];
        if view.follow && row == cursor.row {
            if cursor.index < *scroll {
                *scroll = cursor.index;
            }
            if cursor.index >= *scroll + per_row {
                *scroll = cursor.index + 1 - per_row;
            }
        }
        *scroll = (*scroll).min(len.saturating_sub(per_row));
    }
    view.follow = false;
    let first = view.band_top;
    for (band, row) in (first..Row::ALL.len()).take(bands).enumerate() {
        let band_area = Rect {
            x: area.x,
            y: area.y + u16::try_from(band).unwrap_or(0) * CARD_H,
            width: area.width,
            height: CARD_H,
        };
        view.bands.push((band_area, row));
        draw_band(view, row, band_area, per_row, buf, cx);
    }
    if overflows {
        let line = Rect {
            y: area.y + area.height - 1 - u16::from(status),
            height: 1,
            ..area
        };
        draw_bar(view, line, &lens, per_row, buf, cx);
    }
    if status {
        draw_status(view, area, buf, cx);
    }
    // An empty Board says why, under the rows: it reads the project's change records, and this folder may have none.
    // A tall panel has room for more bands than there are rows.
    let used = u16::try_from(bands.min(Row::ALL.len())).unwrap_or(0) * CARD_H;
    if empty && used + 1 < area.height {
        let note = if view.root.is_some() {
            "No cards here. The Board reads docs/engine/changes/*.md of the folder this session runs in."
        } else {
            "Reading the cards..."
        };
        buf.set_stringn(
            area.x,
            area.y + used + 1,
            note,
            usize::from(area.width),
            cx.theme.fg(Token::Dim),
        );
    }
}

/// The scrollbar on `line`: a row's name and a track under its cards, the thumb as long as the share of the row on
/// screen. The row is the active one (the last selected or scrolled), or, when that one fits, the first row on screen that
/// does not: a row with cards off screen always has a bar somewhere. A held thumb is lit and drawn where the pointer put
/// it.
fn draw_bar(view: &mut BoardView, line: Rect, lens: &[usize], per_row: usize, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let held = match view.drag {
        Some(Drag::Thumb(thumb)) => Some(thumb.at),
        _ => None,
    };
    let overflows = |row: &usize| lens.get(*row).is_some_and(|len| *len > per_row);
    let on_screen = view.bands.iter().map(|(_, row)| *row);
    let row = std::iter::once(view.active_row)
        .chain(on_screen)
        .chain(0..lens.len())
        .find(overflows);
    let width = line.width.saturating_sub(LABEL_W);
    let Some(row) = row.filter(|_| width > 0) else {
        return;
    };
    let len = lens[row];
    let max = len - per_row;
    let cells = usize::from(width);
    // Three cells at least: a thumb the pointer can take.
    let size = (cells * per_row / len).max(3).min(cells);
    let span = cells - size;
    let start = held.map_or_else(
        || span * view.scroll[row].min(max) / max,
        |at| usize::from(at).min(span),
    );
    let (track, fill) = if cx.icons == IconMode::Ascii {
        ("-", "=")
    } else {
        ("░", "█")
    };
    let label_w = LABEL_W.saturating_sub(1);
    buf.set_line(
        line.x,
        line.y,
        &Line::styled(
            fit(Row::ALL[row].label(), usize::from(label_w)),
            cx.theme.fg(Token::Dim),
        ),
        label_w,
    );
    let x = line.x + LABEL_W;
    let style = cx.theme.fg(Token::ScrollbarTrack);
    buf.set_line(x, line.y, &Line::styled(track.repeat(cells), style), width);
    let thumb_style = if held.is_some() {
        cx.theme.fg(Token::Accent).add_modifier(Modifier::BOLD)
    } else {
        cx.theme.fg(Token::ScrollbarThumb)
    };
    let (start, size) = (u16::try_from(start).unwrap_or(0), u16::try_from(size).unwrap_or(width));
    buf.set_line(
        x + start,
        line.y,
        &Line::styled(fill.repeat(usize::from(size)), thumb_style),
        size,
    );
    view.bar = Some(Bar {
        line,
        track: Rect { x, width, ..line },
        row,
        max,
        thumb: (start, size),
    });
}

/// The last line: what a release will do while a card is dragged, else what the last move did, else how a card moves.
fn draw_status(view: &BoardView, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let width = usize::from(area.width);
    let dragged = match &view.drag {
        Some(Drag::Card(card)) if card.moved => Some(card),
        _ => None,
    };
    // The longer text where it fits.
    let pick = |long: String, short: String| {
        if UnicodeWidthStr::width(long.as_str()) <= width {
            long
        } else {
            short
        }
    };
    let (text, token) = if let Some(card) = dragged {
        let text = match view.drop_row() {
            Some(row) => {
                let to = format!("Release to move to {}", Row::ALL[row].label());
                pick(format!("{to} · esc cancels"), to)
            }
            None if view.row_at(card.pointer) == Some(card.from) => pick(
                "Drop on another row · esc cancels".to_owned(),
                "Drop on a row".to_owned(),
            ),
            None => "Release here to cancel".to_owned(),
        };
        (text, Token::Accent)
    } else if let Some(notice) = &view.notice {
        let token = if notice.refused { Token::Warning } else { Token::Success };
        (notice.text.clone(), token)
    } else {
        let hint = pick(
            "Drag a card (or shift+↑↓) to move it · shift+←→ reorders".to_owned(),
            "Drag a card to move it".to_owned(),
        );
        (hint, Token::Dim)
    };
    buf.set_line(
        area.x,
        area.y + area.height - 1,
        &Line::styled(fit(&text, width), cx.theme.fg(token)),
        area.width,
    );
}

/// One row: its label on the left, then its cards from the row's scroll.
fn draw_band(view: &mut BoardView, row: usize, area: Rect, per_row: usize, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let items = view.row_items(Row::ALL[row]);
    let start = view.scroll[row].min(items.len().saturating_sub(per_row));
    let end = (start + per_row).min(items.len());
    let dragged = match &view.drag {
        Some(Drag::Card(card)) if card.moved => Some(card.id.clone()),
        _ => None,
    };
    draw_label(view, row, area, start..end, buf, cx);
    for (k, card) in items[start..end].iter().enumerate() {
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
        let faint = dragged.as_deref() == Some(view.cards()[*card].id.as_str());
        let selected = !faint && view.cursor() == Cursor { row, index };
        let face = face(view, *card);
        draw_card(&face, rect, selected, cx, buf);
        if faint {
            buf.set_style(rect, cx.theme.fg(Token::Dim));
        }
        view.hits.push(Hit {
            area: rect,
            cursor: Cursor { row, index },
        });
    }
    let shown = u16::try_from(items.len().min(per_row)).unwrap_or(0);
    let x = area.x + LABEL_W + shown * (CARD_W + GAP);
    if view.drop_row() == Some(row) && x + CARD_W <= area.x + area.width {
        draw_drop(
            Rect {
                x,
                width: CARD_W,
                ..area
            },
            cx,
            buf,
        );
    }
}

/// A band's label column: the row's name (lit across the column when a dragged card would drop there) and, under it,
/// how many cards it holds, with `‹` and `›` where some are off screen (`shown` are the cards on it).
fn draw_label(view: &BoardView, row: usize, area: Rect, shown: Range<usize>, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let label = Row::ALL[row].label();
    let label_w = LABEL_W.min(area.width).saturating_sub(1);
    let len = view.row_items(Row::ALL[row]).len();
    let before = if shown.start > 0 { "‹ " } else { "" };
    let after = if shown.end < len { " ›" } else { "" };
    let (name, style) = if view.drop_row() == Some(row) {
        (pad(label, usize::from(label_w)), cx.theme.filled(Token::Accent))
    } else if view.cursor().row == row {
        (fit(label, usize::from(label_w)), cx.theme.fg(Token::Accent))
    } else {
        (fit(label, usize::from(label_w)), cx.theme.fg(Token::Text))
    };
    buf.set_line(
        area.x,
        area.y + 1,
        &Line::styled(name, style.add_modifier(Modifier::BOLD)),
        label_w,
    );
    let count = fit(&format!("{before}{len}{after}"), usize::from(label_w));
    // The old Done cards are said, not dropped: how many, and the key that shows or hides them.
    let (old, shown_too) = view.older();
    if Row::ALL[row] == Row::Done && old > 0 {
        let note = if shown_too {
            "a: hide old".to_owned()
        } else {
            format!("a: {old} older")
        };
        let line = Line::styled(fit(&note, usize::from(label_w)), cx.theme.fg(Token::Dim));
        buf.set_line(area.x, area.y + 3, &line, label_w);
    }
    buf.set_line(
        area.x,
        area.y + 2,
        &Line::styled(count, cx.theme.fg(Token::Dim)),
        label_w,
    );
}

/// The box where a dragged card would land: a dashed outline that says so.
fn draw_drop(rect: Rect, cx: &RenderCtx<'_>, buf: &mut Buffer) {
    let inner = usize::from(rect.width) - 2;
    let [top_l, top_r, bottom_l, bottom_r, across, down] = if cx.icons == IconMode::Ascii {
        ["+", "+", "+", "+", "-", ":"]
    } else {
        ["┌", "┐", "└", "┘", "╌", "╎"]
    };
    let blank = " ".repeat(inner);
    let text = pad("      Move here", inner);
    let style = cx.theme.fg(Token::Accent);
    let lines = [
        format!("{top_l}{}{top_r}", across.repeat(inner)),
        format!("{down}{text}{down}"),
        format!("{down}{blank}{down}"),
        format!("{bottom_l}{}{bottom_r}", across.repeat(inner)),
    ];
    for (i, line) in (0u16..).zip(lines) {
        buf.set_line(rect.x, rect.y + i, &Line::styled(line, style), rect.width);
    }
}

/// The face of the card at `i`: its title, its summary and its status dot.
fn face(view: &BoardView, i: usize) -> Face {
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
        cx.theme.filled(Token::Accent).remove_modifier(Modifier::BOLD)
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

/// The details of the open card, in `area`, from the details' scroll.
fn draw_details(view: &mut BoardView, area: Rect, buf: &mut Buffer, cx: &RenderCtx<'_>) {
    let width = usize::from(area.width);
    let (lines, hint) = match view.open_card() {
        Some(card) => (card_details(card, width, cx), "↑↓ scroll · esc back"),
        None => (Vec::new(), "esc back"),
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
