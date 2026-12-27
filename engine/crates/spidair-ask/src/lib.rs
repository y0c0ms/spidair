//! The `ask_user_question` tool for spidair: the questionnaire model, its validation, the text the model reads back,
//! and the tool that hands questionnaires to a host (the TUI or RPC side) over a channel. Behaviour follows the
//! operator's Node harness (`@juicesharp/rpiv-ask-user-question`).

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod format;
mod model;
mod params;
mod tool;

pub use format::format_answers;
pub use model::{
    Answer, AnswerKind, Answers, AskRequest, AskSender, NEXT, OptionItem, Question, Questionnaire, TYPE_SOMETHING,
};
pub use params::Rejection;
pub use tool::{TOOL_NAME, tool};
