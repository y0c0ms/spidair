//! The Submit tab (rpiv's `SubmitTabStrategy`): the answers to review, the missing ones named, and the Submit/Cancel
//! choice.

use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use spidair_ask::{Answer, AnswerKind};

use super::view::{Built, NO_POINTER, NUMBER_SEPARATOR, POINTER, hint_line, label_of};
use super::{AskDialog, Hit};
use crate::theme::{Theme, Token};

const REVIEW: &str = "Review your answers";
const READY: &str = "Ready to submit your answers?";
const INCOMPLETE: &str = "⚠ Answer remaining questions before submitting: ";
const SUBMIT: &str = "Submit answers";
const CANCEL: &str = "Cancel";
const NO_INPUT: &str = "(no input)";

impl AskDialog {
    pub(super) fn submit_body(&self, width: usize, theme: &Theme) -> Built {
        let mut out = Built::default();
        out.push(Line::default());
        out.push(self.tab_bar(theme));
        out.push(Line::default());
        out.push(Line::styled(
            REVIEW,
            theme.fg(Token::Accent).add_modifier(Modifier::BOLD),
        ));
        out.push(Line::default());
        let muted = theme.fg(Token::Muted);
        let mut missing = Vec::new();
        for (i, question) in self.questions.iter().enumerate() {
            match self.tabs[i].answer.as_ref() {
                Some(answer) => {
                    out.push(Line::styled(format!(" ● {}", label_of(question, i)), muted));
                    let line = Line::from(vec![
                        Span::styled("   → ", muted),
                        Span::styled(answer_text(answer), theme.fg(Token::Text)),
                    ]);
                    out.lines.extend(crate::text::wrap(&line, width));
                }
                None => missing.push(label_of(question, i)),
            }
        }
        out.push(Line::default());
        let end = if missing.is_empty() {
            Line::styled(READY, muted)
        } else {
            Line::styled(format!("{INCOMPLETE}{}", missing.join(", ")), theme.fg(Token::Warning))
        };
        out.lines.extend(crate::text::wrap(&end, width));
        for (i, label) in [SUBMIT, CANCEL].into_iter().enumerate() {
            let active = self.choice == i;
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
            out.hits.push((out.y(), Hit::Choice(i)));
            if active {
                out.focus = Some(out.y());
            }
            out.push(Line::from(vec![
                pointer,
                Span::raw(format!("{}{NUMBER_SEPARATOR}", i + 1)),
                Span::styled(label.to_owned(), label_style),
            ]));
        }
        out.push(Line::default());
        out.push(hint_line(
            &[("↑↓", "navigate"), ("enter", "select"), ("esc", "cancel")],
            theme,
        ));
        out
    }
}

/// The text of an answer for the Submit tab's summary.
fn answer_text(answer: &Answer) -> String {
    match answer.kind {
        AnswerKind::Multi => {
            let mut values = answer.selected.clone();
            values.extend(answer.answer.clone());
            if values.is_empty() {
                NO_INPUT.to_owned()
            } else {
                values.join(", ")
            }
        }
        AnswerKind::Custom | AnswerKind::Option => answer.answer.clone().unwrap_or_else(|| NO_INPUT.to_owned()),
    }
}
