//! The text the model reads back (rpiv `format-answer.ts` and `response-envelope.ts`). The wording is pinned by tests:
//! changing it changes what the model is told.

use crate::model::{Answer, AnswerKind, Answers, Questionnaire};

/// What the model reads when the user abandoned the questionnaire, or gave no answer at all.
pub(crate) const DECLINE_MESSAGE: &str = "User declined to answer questions";
/// Opens an answered envelope.
const ENVELOPE_PREFIX: &str = "User has answered your questions:";
/// Closes an answered envelope.
const ENVELOPE_SUFFIX: &str = "You can now continue with the user's answers in mind.";
/// Stands for an answer with no text.
const NO_INPUT: &str = "(no input)";

/// The text for a host's reply: `None` (abandoned) and replies with no answer both read as [`DECLINE_MESSAGE`].
/// Questions the reply leaves out are named in an `unanswered:` segment, so the model can tell "not decided" from
/// "settled".
pub fn format_answers(questionnaire: &Questionnaire, reply: Option<&Answers>) -> String {
    let Some(answers) = reply else {
        return DECLINE_MESSAGE.to_owned();
    };
    let mut segments = Vec::new();
    let mut unanswered = Vec::new();
    for (index, question) in questionnaire.questions().iter().enumerate() {
        match answers.iter().find(|a| a.question_index == index) {
            Some(answer) => segments.push(answer_segment(answer)),
            None => unanswered.push(format!("\"{}\"", question.question)),
        }
    }
    if segments.is_empty() {
        return DECLINE_MESSAGE.to_owned();
    }
    if !unanswered.is_empty() {
        segments.push(format!("unanswered: {}.", unanswered.join(", ")));
    }
    format!("{ENVELOPE_PREFIX} {} {ENVELOPE_SUFFIX}", segments.join(" "))
}

/// Indexes of the questions the reply leaves out (empty when every question is answered).
pub(crate) fn unanswered(questionnaire: &Questionnaire, answers: &Answers) -> Vec<usize> {
    (0..questionnaire.questions().len())
        .filter(|index| !answers.iter().any(|a| a.question_index == *index))
        .collect()
}

/// One answer as `"Q"="A"`, then the preview (single-select options only) and the note when there are any.
fn answer_segment(answer: &Answer) -> String {
    let mut parts = vec![format!("\"{}\"=\"{}\"", answer.question, scalar(answer))];
    if let Some(preview) = answer
        .preview
        .as_deref()
        .filter(|p| !p.is_empty() && answer.kind == AnswerKind::Option)
    {
        parts.push(format!("selected preview: {preview}"));
    }
    if let Some(notes) = answer.notes.as_deref().filter(|n| !n.is_empty()) {
        parts.push(format!("user notes: {notes}"));
    }
    format!("{}.", parts.join(". "))
}

/// The answer as one string: the chosen labels and typed text of a multi-select, or the text of the other kinds.
fn scalar(answer: &Answer) -> String {
    match answer.kind {
        AnswerKind::Multi => {
            let mut values = answer.selected.clone();
            values.extend(answer.answer.as_deref().filter(|t| !t.is_empty()).map(str::to_owned));
            if values.is_empty() {
                NO_INPUT.to_owned()
            } else {
                values.join(", ")
            }
        }
        AnswerKind::Custom => answer
            .answer
            .as_deref()
            .filter(|t| !t.is_empty())
            .unwrap_or(NO_INPUT)
            .to_owned(),
        AnswerKind::Option => answer.answer.as_deref().unwrap_or(NO_INPUT).to_owned(),
    }
}
