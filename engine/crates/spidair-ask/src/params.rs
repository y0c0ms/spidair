//! Tool arguments to a validated [`Questionnaire`]: undo double-encoded JSON, normalise line terminators, then check
//! the limits and labels (rpiv `normalize-params.ts`, `validate-questionnaire.ts`).

use std::mem::take;

use serde::Deserialize;
use serde_json::Value;

use crate::model::{NEXT, OptionItem, Question, Questionnaire, TYPE_SOMETHING};

/// Most questions per invocation.
pub(crate) const MAX_QUESTIONS: usize = 4;
/// Fewest options per question.
pub(crate) const MIN_OPTIONS: usize = 2;
/// Most options per question.
pub(crate) const MAX_OPTIONS: usize = 4;
/// Longest header, in characters.
pub(crate) const MAX_HEADER_CHARS: usize = 16;
/// Longest option label, in characters.
pub(crate) const MAX_LABEL_CHARS: usize = 60;

/// Labels an author may not use for an option; the runtime rows own them.
const RESERVED_LABELS: [&str; 3] = ["Other", TYPE_SOMETHING, NEXT];

/// A rejected invocation: a stable `code` for the details and the `Error: ...` text for the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// Machine-readable reason (the source's `QuestionnaireError` codes).
    pub code: &'static str,
    /// Text the model reads.
    pub message: String,
}

impl Rejection {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Deserialize)]
struct Params {
    questions: Vec<Question>,
}

impl Questionnaire {
    /// Decodes and validates the tool arguments (`{"questions": [...]}`).
    pub fn from_args(args: Value) -> Result<Self, Rejection> {
        let params: Params = serde_json::from_value(prepare_arguments(args))
            .map_err(|e| Rejection::new("invalid_arguments", format!("Error: invalid arguments: {e}")))?;
        let mut questions = params.questions;
        for question in &mut questions {
            normalize_question(question);
        }
        validate(&questions)?;
        Ok(Self(questions))
    }
}

/// Some models send `questions`, or one of its questions or options, as a JSON string. A string is decoded only when
/// it parses to the shape expected there; anything else is left alone so validation reports the real problem.
fn prepare_arguments(mut args: Value) -> Value {
    let Value::Object(map) = &mut args else {
        return args;
    };
    if let Some(questions) = map.get_mut("questions") {
        *questions = match decode_as(take(questions), Value::is_array) {
            Value::Array(items) => Value::Array(items.into_iter().map(prepare_question).collect()),
            other => other,
        };
    }
    args
}

fn prepare_question(question: Value) -> Value {
    let mut question = decode_as(question, Value::is_object);
    if let Some(options) = question.get_mut("options") {
        *options = match decode_as(take(options), Value::is_array) {
            Value::Array(items) => Value::Array(items.into_iter().map(|o| decode_as(o, Value::is_object)).collect()),
            other => other,
        };
    }
    question
}

/// A JSON string whose parsed value passes `wanted` becomes that value; anything else is returned unchanged.
fn decode_as(value: Value, wanted: fn(&Value) -> bool) -> Value {
    if let Value::String(text) = &value
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
        && wanted(&parsed)
    {
        return parsed;
    }
    value
}

/// Line terminators in model text: `\r\n` becomes `\n` (multi-line previews stay intact), a lone `\r` is deleted. A raw
/// carriage return is a cursor-control byte that would scramble the terminal rows.
fn normalize_line_terminators(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "")
}

fn normalize_question(question: &mut Question) {
    question.question = normalize_line_terminators(&question.question);
    question.header = normalize_line_terminators(&question.header);
    for option in &mut question.options {
        normalize_option(option);
    }
}

fn normalize_option(option: &mut OptionItem) {
    option.label = normalize_line_terminators(&option.label);
    option.description = normalize_line_terminators(&option.description);
    if let Some(preview) = &mut option.preview {
        *preview = normalize_line_terminators(preview);
    }
}

/// The checks of rpiv's `validateQuestionnaire`, in its order, plus the schema limits (header and label lengths, the
/// option maximum) that the source enforces through its JSON schema.
fn validate(questions: &[Question]) -> Result<(), Rejection> {
    if questions.is_empty() {
        return Err(Rejection::new(
            "no_questions",
            "Error: At least one question is required",
        ));
    }
    if questions.len() > MAX_QUESTIONS {
        return Err(Rejection::new(
            "too_many_questions",
            format!("Error: At most {MAX_QUESTIONS} questions are allowed per invocation"),
        ));
    }
    for (i, question) in questions.iter().enumerate() {
        if questions[..i]
            .iter()
            .any(|earlier| earlier.question == question.question)
        {
            return Err(Rejection::new(
                "duplicate_question",
                "Error: Question text must be unique within an invocation",
            ));
        }
    }
    questions.iter().try_for_each(validate_question)
}

fn validate_question(question: &Question) -> Result<(), Rejection> {
    if question.header.chars().count() > MAX_HEADER_CHARS {
        return Err(Rejection::new(
            "header_too_long",
            format!("Error: Question header must be at most {MAX_HEADER_CHARS} characters"),
        ));
    }
    if question.options.len() < MIN_OPTIONS {
        return Err(Rejection::new(
            "empty_options",
            format!("Error: Each question requires at least {MIN_OPTIONS} options"),
        ));
    }
    if question.options.len() > MAX_OPTIONS {
        return Err(Rejection::new(
            "too_many_options",
            format!("Error: At most {MAX_OPTIONS} options are allowed per question"),
        ));
    }
    for (i, option) in question.options.iter().enumerate() {
        if option.label.chars().count() > MAX_LABEL_CHARS {
            return Err(Rejection::new(
                "label_too_long",
                format!("Error: Option label must be at most {MAX_LABEL_CHARS} characters"),
            ));
        }
        if RESERVED_LABELS.contains(&option.label.as_str()) {
            return Err(Rejection::new(
                "reserved_label",
                format!("Error: Option label is reserved ({})", RESERVED_LABELS.join(", ")),
            ));
        }
        if question.options[..i]
            .iter()
            .any(|earlier| earlier.label == option.label)
        {
            return Err(Rejection::new(
                "duplicate_option_label",
                "Error: Option labels must be unique within a question",
            ));
        }
    }
    Ok(())
}
