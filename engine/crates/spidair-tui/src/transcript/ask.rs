//! The `ask_user_question` card after rpiv-ask-user-question's transcript view (`view/transcript.ts`). The call line
//! names the questions by their chips (`Ask Database · Features`); while they are open each question sits under its
//! chip. Once answered, one `✓ answer` line for a single question, an aligned header/answer table for several, `✗ no
//! answer` when declined, and `✗ <message>` when the call failed. Malformed arguments or details fall back to plain
//! text, never a panic.

use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use serde::Deserialize;
use serde_json::Value;
use spidair_ask::{Answer, AnswerKind};
use spidair_types::ToolOutput;

use super::block::content_text;
use crate::prompt_frame::icons::{IconMode, glyphs};
use crate::text;
use crate::theme::{Theme, Token};

const INDENT: &str = "  ";
const COLUMN_GAP: &str = "  ";
/// Shown for an answer with no text (rpiv's `NO_INPUT_PLACEHOLDER`).
const NO_INPUT: &str = "(no input)";
/// Suffix the model may add to the recommended option's label; it is not part of the answer.
const RECOMMENDED: &str = " (Recommended)";

/// The `questions` the model asked, as far as they could be read.
#[derive(Default)]
struct Asked {
    header: String,
    question: String,
}

/// The `details` of the tool result (`{"answers": [...], "cancelled": bool, "error": code?}`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Details {
    #[serde(default)]
    answers: Vec<Answer>,
    #[serde(default)]
    cancelled: bool,
    error: Option<Value>,
}

/// The card at `width`: the call line, then the question rows while asking or the receipt once `result` is there.
pub(super) fn card(
    args: &Value,
    result: Option<&ToolOutput>,
    expanded: bool,
    theme: &Theme,
    width: usize,
    icons: IconMode,
) -> Vec<Line<'static>> {
    let questions = questions(args);
    let mut lines = call_line(&questions, theme, width);
    match result {
        None => lines.extend(question_rows(&questions, theme, width)),
        Some(out) => lines.extend(receipt(out, &questions, expanded, theme, width, icons)),
    }
    lines
}

/// The questions in `args.questions`. A string holding the array (a double-encoded argument) is decoded too.
fn questions(args: &Value) -> Vec<Asked> {
    let parsed;
    let list = match args.get("questions") {
        Some(Value::String(text)) => {
            parsed = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
            &parsed
        }
        Some(other) => other,
        None => return Vec::new(),
    };
    list.as_array()
        .map(|items| {
            items
                .iter()
                .map(|q| Asked {
                    header: text_field(q, "header"),
                    question: text_field(q, "question"),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn text_field(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// `Ask` in bold, then the non-empty chips joined by ` · `.
fn call_line(questions: &[Asked], theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let mut spans = vec![Span::styled(
        "Ask",
        theme.fg(Token::ToolTitle).add_modifier(Modifier::BOLD),
    )];
    let chips: Vec<&str> = questions
        .iter()
        .map(|q| q.header.as_str())
        .filter(|h| !h.is_empty())
        .collect();
    if !chips.is_empty() {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(chips.join(" · "), theme.fg(Token::Accent)));
    }
    text::wrap(&Line::from(spans), width)
}

/// Column width of the chips: the widest header, so the answers line up.
fn header_width(questions: &[Asked]) -> usize {
    questions
        .iter()
        .map(|q| Line::from(q.header.as_str()).width())
        .max()
        .unwrap_or(0)
}

/// `  header<gap>`: the chip padded to the header column, indented as rpiv's table.
fn row_prefix(header: &str, column: usize, theme: &Theme) -> Vec<Span<'static>> {
    let pad = column.saturating_sub(Line::from(header).width());
    vec![
        Span::raw(INDENT),
        Span::styled(format!("{header}{}", " ".repeat(pad)), theme.fg(Token::Muted)),
        Span::raw(COLUMN_GAP),
    ]
}

/// Each question under its chip while the questionnaire is open.
fn question_rows(questions: &[Asked], theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let column = header_width(questions);
    questions
        .iter()
        .flat_map(|q| {
            let text = Line::from(Span::styled(q.question.clone(), theme.fg(Token::Text)));
            hanging(&row_prefix(&q.header, column, theme), &text, width)
        })
        .collect()
}

/// The result: an error, the plain `✓` when the details are unreadable, `✗ no answer` when declined, else the answers.
fn receipt(
    out: &ToolOutput,
    questions: &[Asked],
    expanded: bool,
    theme: &Theme,
    width: usize,
    icons: IconMode,
) -> Vec<Line<'static>> {
    let g = glyphs(icons);
    let details = out
        .details
        .as_ref()
        .and_then(|d| serde_json::from_value::<Details>(d.clone()).ok());
    if out.is_error || details.as_ref().is_some_and(|d| d.error.is_some()) {
        let first = content_text(&out.content).lines().next().unwrap_or_default().to_owned();
        return text::wrap(
            &Line::from(Span::styled(format!("{} {first}", g.failed), theme.fg(Token::Error))),
            width,
        );
    }
    let Some(details) = details else {
        return vec![Line::from(Span::styled(g.done, theme.fg(Token::Success)))];
    };
    if details.cancelled {
        return text::wrap(
            &Line::from(Span::styled(format!("{} no answer", g.failed), theme.fg(Token::Dim))),
            width,
        );
    }
    if questions.len() > 1 {
        table(&details.answers, questions, expanded, theme, width, icons)
    } else {
        single(&details.answers, questions.first(), expanded, theme, width, icons)
    }
}

/// One answer as `✓ answer`, with the question and note under it when expanded (or noted).
fn single(
    answers: &[Answer],
    question: Option<&Asked>,
    expanded: bool,
    theme: &Theme,
    width: usize,
    icons: IconMode,
) -> Vec<Line<'static>> {
    let answer = answers.first();
    let check = vec![Span::styled(
        format!("{} ", glyphs(icons).done),
        theme.fg(Token::Success),
    )];
    let mut lines = hanging(&check, &answer_line(answer, theme), width);
    let question = question.map(|q| q.question.as_str()).filter(|_| expanded);
    lines.extend(details(answer, question, INDENT, theme, width, icons));
    lines
}

/// One row per question: its chip and the answer, the details under each.
fn table(
    answers: &[Answer],
    questions: &[Asked],
    expanded: bool,
    theme: &Theme,
    width: usize,
    icons: IconMode,
) -> Vec<Line<'static>> {
    let column = header_width(questions);
    let indent = " ".repeat(INDENT.len() + column + COLUMN_GAP.len());
    questions
        .iter()
        .enumerate()
        .flat_map(|(i, q)| {
            let answer = answers.iter().find(|a| a.question_index == i);
            let question = expanded.then_some(q.question.as_str());
            let mut lines = hanging(
                &row_prefix(&q.header, column, theme),
                &answer_line(answer, theme),
                width,
            );
            lines.extend(details(answer, question, &indent, theme, width, icons));
            lines
        })
        .collect()
}

/// The answer's choices and typed text, `(no input)` when there are none, `not answered` without an answer.
fn answer_line(answer: Option<&Answer>, theme: &Theme) -> Line<'static> {
    let Some(answer) = answer else {
        return Line::from(Span::styled("not answered", theme.fg(Token::Dim)));
    };
    let typed = answer
        .answer
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{t}\""));
    let picks: Vec<String> = match answer.kind {
        AnswerKind::Option => answer.answer.as_deref().map(label).into_iter().collect(),
        AnswerKind::Custom => typed.into_iter().collect(),
        AnswerKind::Multi => answer.selected.iter().map(|s| label(s)).chain(typed).collect(),
    };
    let picks: Vec<String> = picks.into_iter().filter(|p| !p.is_empty()).collect();
    let text = if picks.is_empty() {
        NO_INPUT.to_owned()
    } else {
        picks.join(", ")
    };
    Line::from(Span::styled(text, theme.fg(Token::ToolOutput)))
}

fn label(text: &str) -> String {
    text.strip_suffix(RECOMMENDED).unwrap_or(text).to_owned()
}

/// Under an answer: the question (when expanded), the chosen preview with its `│` gutter, then the note.
fn details(
    answer: Option<&Answer>,
    question: Option<&str>,
    indent: &str,
    theme: &Theme,
    width: usize,
    icons: IconMode,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let dim = |text: String| Span::styled(text, theme.fg(Token::Dim));
    if let Some(question) = question {
        let text = Line::from(dim(question.to_owned()));
        lines.extend(hanging(&[Span::raw(indent.to_owned())], &text, width));
    }
    let preview = answer.and_then(|a| a.preview.as_deref()).filter(|p| !p.is_empty());
    if let (Some(_), Some(preview)) = (question, preview) {
        for line in preview.lines().filter(|l| !l.trim_start().starts_with("```")) {
            let row = Line::from(vec![Span::raw(indent.to_owned()), dim(format!("│ {line}"))]);
            lines.push(text::clip(&row, width));
        }
    }
    if let Some(note) = answer.and_then(|a| a.notes.as_deref()).filter(|n| !n.is_empty()) {
        let text = Line::from(dim(format!("{} {note}", glyphs(icons).editing)));
        lines.extend(hanging(&[Span::raw(indent.to_owned())], &text, width));
    }
    lines
}

/// `prefix`, then `text` wrapped to the width left after it; the continuation lines align under the text.
fn hanging(prefix: &[Span<'static>], text: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let indent = Line::from(prefix.to_vec()).width();
    let body = text::wrap(text, width.saturating_sub(indent).max(1));
    body.into_iter()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 {
                prefix.to_vec()
            } else {
                vec![Span::raw(" ".repeat(indent))]
            };
            Line::from(lead.into_iter().chain(line.spans).collect::<Vec<_>>())
        })
        .collect()
}
