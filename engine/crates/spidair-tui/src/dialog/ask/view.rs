//! Drawing the questionnaire (rpiv's `DialogView`): a rule, the tab bar (several questions), the question, its list and
//! preview, the key hints, a rule. The Submit tab lists the answers and the Submit/Cancel choice. [`AskDialog::build`]
//! lays it out as lines; the caller paints them and keeps the clickable rows and the cursor it reports.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use spidair_ask::{Answer, AnswerKind, NEXT, OptionItem, Question, TYPE_SOMETHING};
use unicode_segmentation::UnicodeSegmentation;

use super::preview::preview_box;
use super::{AskDialog, Hit, Row};
use crate::text;
use crate::theme::{Theme, Token};

/// The side-by-side layout (options left, preview right) from this width (rpiv's `PREVIEW_MIN_WIDTH`).
const SIDE_BY_SIDE_MIN_WIDTH: usize = 100;
/// Columns between the list and the preview box.
const PREVIEW_GAP: usize = 2;
/// Narrowest list column, and narrowest preview box.
const MIN_LIST_WIDTH: usize = 30;
const MIN_PREVIEW_WIDTH: usize = 45;
pub(super) const POINTER: &str = "❯ ";
pub(super) const NO_POINTER: &str = "  ";
const CHECKED: &str = "[✔] ";
const UNCHECKED: &str = "[ ] ";
const CONFIRMED: &str = " ✔";
pub(super) const NUMBER_SEPARATOR: &str = ". ";
const SEPARATOR: &str = " · ";

/// Lines of a laid-out part: the lines, the clickable lines (relative row) and the cursor (relative column, row).
#[derive(Debug, Default)]
pub(super) struct Built {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) hits: Vec<(u16, Hit)>,
    pub(super) cursor: Option<(u16, u16)>,
    /// The last row of what has the keys, so a dialog taller than the screen shows it.
    pub(super) focus: Option<u16>,
}

impl Built {
    pub(super) fn y(&self) -> u16 {
        u16::try_from(self.lines.len()).unwrap_or(u16::MAX)
    }

    pub(super) fn push(&mut self, line: Line<'static>) {
        self.lines.push(line);
    }

    /// Appends `part` below this one, moving its clickable rows and cursor down with it.
    pub(super) fn append(&mut self, part: Built) {
        let base = self.y();
        self.hits.extend(part.hits.into_iter().map(|(y, hit)| (base + y, hit)));
        self.cursor = part.cursor.map(|(x, y)| (x, base + y)).or(self.cursor);
        self.focus = part.focus.map(|y| base + y).or(self.focus);
        self.lines.extend(part.lines);
    }
}

/// The rows that stay at the foot of a window: the blank row, the key hints and the closing rule.
const FOOT: usize = 3;

impl Built {
    /// The dialog in `height` rows: when it is taller, the top rule and the foot stay and the rows between them scroll to
    /// what has the keys, with a row of what follows it.
    pub(super) fn fitted(mut self, height: u16) -> Self {
        let height = usize::from(height);
        if self.lines.len() <= height || height <= FOOT + 1 {
            return self;
        }
        let view = height - FOOT - 1;
        let body = self.lines.len() - FOOT - 1;
        // Rows counted from the first one under the top rule.
        let focus = self.focus.map_or(0, |y| usize::from(y).saturating_sub(1));
        let top = (focus + 2).saturating_sub(view).min(body - view);
        let skip = u16::try_from(top).unwrap_or(u16::MAX);
        let shown = |y: u16| {
            let row = usize::from(y).checked_sub(top + 1)?;
            (row < view).then(|| y - skip)
        };
        self.lines.drain(1..=top);
        self.lines.drain(view + 1..self.lines.len() - FOOT);
        self.hits = self
            .hits
            .into_iter()
            .filter_map(|(y, hit)| Some((shown(y)?, hit)))
            .collect();
        self.cursor = self.cursor.and_then(|(x, y)| Some((x, shown(y)?)));
        self
    }
}

/// Columns inside the padding for a dialog `width` columns wide.
pub(super) fn inner(width: u16) -> u16 {
    width.saturating_sub(2)
}

/// The rows of a question, in order: its options, the typed row, and (multi-select) Next.
pub(super) fn rows_of(question: &Question) -> Vec<Row> {
    let options = (0..question.options.len()).map(Row::Option);
    let next = question.multi_select.then_some(Row::Next);
    options.chain([Row::Other]).chain(next).collect()
}

/// The row to open a question on: its answered option, or Next after a multi-select answer; else the first row.
pub(super) fn answered_focus(question: &Question, answer: Option<&Answer>) -> usize {
    let rows = rows_of(question);
    let position = |row: Row| rows.iter().position(|r| *r == row);
    let found = match answer.map(|a| a.kind) {
        Some(AnswerKind::Option) => answer
            .and_then(|a| {
                question
                    .options
                    .iter()
                    .position(|o| Some(&o.label) == a.answer.as_ref())
            })
            .and_then(|i| position(Row::Option(i))),
        Some(AnswerKind::Multi) => position(Row::Next),
        _ => None,
    };
    found.unwrap_or(0)
}

/// The label of a question's tab and chip: its header, or `Q<n>`.
pub(super) fn label_of(question: &Question, index: usize) -> String {
    if question.header.is_empty() {
        format!("Q{}", index + 1)
    } else {
        question.header.clone()
    }
}

/// The inverse highlight of the focused tab or chip.
pub(super) fn highlight(theme: &Theme) -> Style {
    theme.bg(Token::SelectedBg).patch(theme.fg(Token::Text))
}

/// Dim text joined with the separator: the key hints.
pub(super) fn hint_line(parts: &[&str], theme: &Theme) -> Line<'static> {
    Line::styled(parts.join(SEPARATOR), theme.fg(Token::Dim))
}

/// The checkbox of a multi-select row.
fn checkbox(on: bool, theme: &Theme) -> Span<'static> {
    if on {
        Span::styled(CHECKED, theme.fg(Token::Accent))
    } else {
        Span::styled(UNCHECKED, theme.fg(Token::Muted))
    }
}

fn has_preview(option: &OptionItem) -> bool {
    option.preview.as_deref().is_some_and(|p| !p.is_empty())
}

/// Width of the option numbers' column: digits of the numbered rows (options and the typed row).
fn number_width(question: &Question) -> usize {
    (question.options.len() + 1).to_string().len()
}

/// The list column's width: the longest label with its prefix, between the minimum and what the preview leaves.
fn list_width(question: &Question, width: usize) -> usize {
    let widest = question
        .options
        .iter()
        .map(|o| text::width(&o.label))
        .max()
        .unwrap_or(0);
    let wanted = widest + number_width(question) + 4 + 2;
    let cap = (width / 2).min(width.saturating_sub(PREVIEW_GAP + MIN_PREVIEW_WIDTH));
    wanted.min(cap).max(MIN_LIST_WIDTH)
}

/// Lines under a row: the first gets `lead` before it, the others get `indent` columns of spaces.
fn indented(lines: Vec<Line<'static>>, lead: Vec<Span<'static>>, indent: usize) -> Vec<Line<'static>> {
    let mut lead = Some(lead).filter(|l| !l.is_empty());
    lines
        .into_iter()
        .map(|line| {
            let mut spans = lead.take().unwrap_or_else(|| vec![Span::raw(" ".repeat(indent))]);
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect()
}

/// Pads `line` with spaces to `width` columns.
fn padded(line: Line<'static>, width: usize) -> Line<'static> {
    let fill = width.saturating_sub(line.width());
    let mut spans = line.spans;
    spans.push(Span::raw(" ".repeat(fill)));
    Line::from(spans)
}

impl AskDialog {
    /// The whole dialog at `width` inner columns: the rules around the body, with clickable rows and the cursor.
    pub(super) fn build(&self, width: u16, theme: &Theme) -> Built {
        let width = usize::from(width).max(1);
        let rule = Line::styled("─".repeat(width + 2), theme.fg(Token::Border));
        let mut out = Built::default();
        out.push(rule.clone());
        if self.on_submit() {
            out.append(self.submit_body(width, theme));
        } else {
            out.append(self.question_body(width, theme));
        }
        out.push(rule);
        out
    }

    pub(super) fn tab_bar(&self, theme: &Theme) -> Line<'static> {
        let mut spans = vec![Span::raw(" ← ")];
        for (i, question) in self.questions.iter().enumerate() {
            let answered = self.tabs[i].answer.is_some();
            let mark = if answered { "■" } else { "□" };
            let style = if i == self.current {
                highlight(theme)
            } else if answered {
                theme.fg(Token::Success)
            } else {
                theme.fg(Token::Muted)
            };
            spans.push(Span::styled(format!(" {mark} {} ", label_of(question, i)), style));
            spans.push(Span::raw(" "));
        }
        let all = self.tabs.iter().all(|t| t.answer.is_some());
        let style = if self.on_submit() {
            highlight(theme)
        } else if all {
            theme.fg(Token::Success)
        } else {
            theme.fg(Token::Dim)
        };
        spans.push(Span::styled(" ✓ Submit ", style));
        spans.push(Span::raw(" →"));
        Line::from(spans)
    }

    fn question_body(&self, width: usize, theme: &Theme) -> Built {
        let mut out = Built::default();
        let Some(question) = self.questions.get(self.current) else {
            return out;
        };
        out.push(Line::default());
        if self.multi_question() {
            out.push(self.tab_bar(theme));
            out.push(Line::default());
        } else if !question.header.is_empty() {
            out.push(Line::styled(format!(" {} ", question.header), highlight(theme)));
            out.push(Line::default());
        }
        let bold = Style::default()
            .add_modifier(Modifier::BOLD)
            .patch(theme.fg(Token::Text));
        for line in text::wrap(&Line::styled(question.question.clone(), bold), width) {
            out.push(line);
        }
        out.push(Line::default());
        out.append(self.question_list(question, width, theme));
        out.push(Line::default());
        out.push(self.question_hints(question, theme));
        out
    }

    /// The list, with the preview beside it (side by side from 100 columns) or below it, when the question is a
    /// single-select with previews and an option is focused.
    fn question_list(&self, question: &Question, width: usize, theme: &Theme) -> Built {
        let focused = self.focus_row();
        let preview = match focused {
            Some(Row::Option(i)) if !question.multi_select && question.options.iter().any(has_preview) => Some(
                question
                    .options
                    .get(i)
                    .and_then(|o| o.preview.as_deref())
                    .filter(|p| !p.is_empty()),
            ),
            _ => None,
        };
        let Some(preview) = preview else {
            return self.list(question, width, theme);
        };
        if width < SIDE_BY_SIDE_MIN_WIDTH {
            let mut out = self.list(question, width, theme);
            out.push(Line::default());
            for line in preview_box(preview, width, theme) {
                out.push(line);
            }
            return out;
        }
        let left = list_width(question, width);
        let list = self.list(question, left, theme);
        let right = preview_box(preview, width - left - PREVIEW_GAP, theme);
        let mut out = Built {
            hits: list.hits.clone(),
            focus: list.focus,
            ..Built::default()
        };
        let gap = Span::raw(" ".repeat(PREVIEW_GAP));
        for i in 0..list.lines.len().max(right.len()) {
            let mut spans = list
                .lines
                .get(i)
                .map_or_else(|| vec![Span::raw(" ".repeat(left))], |l| padded(l.clone(), left).spans);
            spans.push(gap.clone());
            if let Some(line) = right.get(i) {
                spans.extend(line.spans.iter().cloned());
            }
            out.push(Line::from(spans));
        }
        out
    }

    /// The option rows of a question, `width` columns wide: pointer, number, checkbox, label, description.
    fn list(&self, question: &Question, width: usize, theme: &Theme) -> Built {
        let mut out = Built::default();
        let focus = self.focus_row();
        let number = number_width(question);
        for row in rows_of(question) {
            let active = focus == Some(row);
            let pointer = if active {
                Span::styled(POINTER, theme.fg(Token::Accent))
            } else {
                Span::raw(NO_POINTER)
            };
            let label_style = if active {
                theme.fg(Token::Accent).add_modifier(Modifier::BOLD)
            } else {
                theme.fg(Token::Text)
            };
            let mut prefix = vec![pointer];
            let (label, description) = self.row_label(question, row, number, &mut prefix, theme);
            let indent = prefix.iter().map(|s| text::width(&s.content)).sum::<usize>();
            let content = width.saturating_sub(indent).max(1);
            let start = out.y();
            if row == Row::Other {
                let line = self.typed_row(prefix, content, &mut out, theme);
                out.push(line);
            } else {
                let lines = text::wrap(&Line::styled(label, label_style), content);
                out.lines.extend(indented(lines, prefix, indent));
            }
            if let Some(description) = description {
                let lines = text::wrap(&Line::styled(description, theme.fg(Token::Muted)), content);
                out.lines.extend(indented(lines, Vec::new(), indent));
            }
            out.hits.extend((start..out.y()).map(|y| (y, Hit::Row(row))));
            if active {
                out.focus = Some(out.y().saturating_sub(1));
            }
        }
        out
    }

    /// A row's label and description, with its checkbox and number pushed onto `prefix`.
    fn row_label(
        &self,
        question: &Question,
        row: Row,
        number: usize,
        prefix: &mut Vec<Span<'static>>,
        theme: &Theme,
    ) -> (String, Option<String>) {
        let tab = &self.tabs[self.current];
        match row {
            Row::Option(i) => {
                let option = &question.options[i];
                prefix.push(Span::raw(format!("{:>number$}{NUMBER_SEPARATOR}", i + 1)));
                if question.multi_select {
                    prefix.push(checkbox(tab.checked.contains(&i), theme));
                }
                let confirmed = !question.multi_select
                    && tab
                        .answer
                        .as_ref()
                        .is_some_and(|a| a.answer.as_deref() == Some(option.label.as_str()));
                let label = if confirmed {
                    format!("{}{CONFIRMED}", option.label)
                } else {
                    option.label.clone()
                };
                (label, Some(option.description.clone()).filter(|d| !d.is_empty()))
            }
            Row::Other => {
                prefix.push(Span::raw(format!(
                    "{:>number$}{NUMBER_SEPARATOR}",
                    question.options.len() + 1
                )));
                if question.multi_select {
                    prefix.push(checkbox(!tab.draft.is_blank(), theme));
                }
                (TYPE_SOMETHING.to_owned(), None)
            }
            Row::Next => (NEXT.to_owned(), None),
        }
    }

    /// The "Type something." row as one line: the typed text windowed to `content` columns with the cursor drawn on it
    /// (recorded in `out`), or the placeholder while empty.
    fn typed_row(&self, prefix: Vec<Span<'static>>, content: usize, out: &mut Built, theme: &Theme) -> Line<'static> {
        let tab = &self.tabs[self.current];
        let focused = self.on_other();
        let indent = prefix.iter().map(|s| text::width(&s.content)).sum::<usize>();
        let style = if focused {
            theme.fg(Token::Accent).add_modifier(Modifier::BOLD)
        } else {
            theme.fg(Token::Text)
        };
        let mut spans = prefix;
        let text = tab.draft.text();
        if text.is_empty() {
            spans.push(Span::styled(TYPE_SOMETHING, theme.fg(Token::Dim)));
            if focused {
                out.cursor = Some((u16::try_from(indent).unwrap_or(0), out.y()));
            }
        } else if !focused {
            spans.push(Span::styled(text.to_owned(), style));
        } else {
            let (start, col) = tab.draft.window(content);
            let (before, after) = tab.draft.split_at_cursor(start);
            let cell = after.graphemes(true).next().unwrap_or(" ");
            spans.push(Span::styled(before.to_owned(), style));
            spans.push(Span::styled(cell.to_owned(), style.add_modifier(Modifier::REVERSED)));
            // `cell` is a stand-in space when the cursor sits at the end, so strip it only when it is really there.
            spans.push(Span::styled(after.strip_prefix(cell).unwrap_or("").to_owned(), style));
            out.cursor = Some((u16::try_from(indent + col).unwrap_or(0), out.y()));
        }
        Line::from(spans)
    }

    fn question_hints(&self, question: &Question, theme: &Theme) -> Line<'static> {
        let typing = self.on_other();
        let mut parts = vec!["Enter to select", "↑/↓ to navigate"];
        if question.multi_select {
            parts.push("Space to toggle");
        }
        if self.multi_question() {
            parts.push("Tab to switch questions");
        }
        if typing {
            parts.push("Ctrl+U to clear");
        }
        parts.push("Esc to cancel");
        hint_line(&parts, theme)
    }
}

#[cfg(test)]
mod fitted_tests {
    use super::*;

    /// A top rule, the body rows `1` to `7`, the three rows of the foot; the focus on `focus`, a click target and the
    /// cursor on every row.
    fn tall(focus: u16) -> Built {
        let rows = ["rule", "1", "2", "3", "4", "5", "6", "7", "blank", "hints", "end"];
        Built {
            lines: rows.iter().map(|row| Line::raw(*row)).collect(),
            hits: (0..11).map(|y| (y, Hit::Choice(usize::from(y)))).collect(),
            cursor: Some((2, focus)),
            focus: Some(focus),
        }
    }

    fn shown(built: &Built) -> Vec<String> {
        built.lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_dialog_that_fits_is_left_whole() {
        assert_eq!(shown(&tall(7).fitted(11)).len(), 11);
        assert_eq!(shown(&tall(7).fitted(4)).len(), 11, "no room to scroll in");
    }

    #[test]
    fn the_rows_between_the_rule_and_the_foot_scroll_to_the_focus_and_the_row_after_it() {
        // Seven rows of body in three: the focused row is the second to last, so the one after it shows.
        let built = tall(5).fitted(7);
        assert_eq!(shown(&built), ["rule", "4", "5", "6", "blank", "hints", "end"]);
        assert_eq!(built.cursor, Some((2, 2)), "the cursor moves with its row");
        let choice = |y, was| (y, Hit::Choice(was));
        assert_eq!(
            built.hits,
            [choice(1, 4), choice(2, 5), choice(3, 6)],
            "and so do the targets"
        );
        assert_eq!(
            shown(&tall(1).fitted(7)),
            ["rule", "1", "2", "3", "blank", "hints", "end"]
        );
        assert_eq!(
            shown(&tall(7).fitted(7)),
            ["rule", "5", "6", "7", "blank", "hints", "end"]
        );
        assert_eq!(shown(&tall(7).fitted(5)), ["rule", "7", "blank", "hints", "end"]);
    }
}
