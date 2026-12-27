//! The questionnaire and its answers: what the tool sends to a host and what the host sends back.

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

/// The free-text row every question gets; choosing it lets the user type their own answer.
pub const TYPE_SOMETHING: &str = "Type something.";

/// The submit row multi-select questions get; it commits the question.
pub const NEXT: &str = "Next";

/// One choice of a question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionItem {
    /// Text the user sees and selects (1 to 60 characters).
    pub label: String,
    /// What choosing it means.
    pub description: String,
    /// Markdown shown while the option is focused (single-select only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// One question with its choices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    /// The full question text; unique within a questionnaire.
    pub question: String,
    /// Short chip shown next to the question (at most 16 characters).
    pub header: String,
    /// Two to four choices.
    pub options: Vec<OptionItem>,
    /// True when several choices may be selected.
    #[serde(default)]
    pub multi_select: bool,
}

/// A validated set of one to four questions.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Questionnaire(pub(crate) Vec<Question>);

impl Questionnaire {
    /// The questions, in the order the model asked them.
    pub fn questions(&self) -> &[Question] {
        &self.0
    }
}

/// The kind of answer to one question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnswerKind {
    /// One of the authored options (`answer` is its label).
    Option,
    /// Typed text through the "Type something." row (`answer` is the text).
    Custom,
    /// Several options (`selected`), with optional typed text in `answer`.
    Multi,
}

/// The answer to one question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    /// Index of the question in the questionnaire.
    pub question_index: usize,
    /// The question text, copied for the record.
    pub question: String,
    /// Which kind of answer this is.
    pub kind: AnswerKind,
    /// The label (option), the typed text (custom), or the typed text beside `selected` (multi).
    pub answer: Option<String>,
    /// Chosen option labels, in authored order (multi only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub selected: Vec<String>,
    /// The user's note on this answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// The preview of the option picked (single-select option answers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// The answers of a questionnaire. Questions without an answer may be missing (a partial submit).
pub type Answers = Vec<Answer>;

/// One questionnaire for a host to show. The host answers on `reply`: `Some` for answers, `None` when the user
/// abandoned the questionnaire (Esc). Dropping `reply` without answering counts as no host.
#[derive(Debug)]
pub struct AskRequest {
    /// The questions to show.
    pub questionnaire: Questionnaire,
    /// Where the host sends the outcome.
    pub reply: oneshot::Sender<Option<Answers>>,
}

/// The handle the tool uses to reach a host (the TUI or RPC side).
pub type AskSender = mpsc::UnboundedSender<AskRequest>;
