//! A refused new prompt goes back to the editor as a draft (the session's history is unchanged by the refusal). The
//! draft is put before any text typed since, so no text is lost.

use std::time::Instant;

use spidair_types::{AgentEvent, AssistantMessage, Message, REFUSED_PROMPT_KEY, StopReason, UserMessage};

use super::App;
use crate::theme::Theme;

fn refused_turn() -> AgentEvent {
    let mut answer = AssistantMessage {
        stop_reason: StopReason::Error,
        error_message: Some("the provider refused the new prompt".to_owned()),
        ..AssistantMessage::default()
    };
    answer.extra.insert(REFUSED_PROMPT_KEY.to_owned(), true.into());
    AgentEvent::TurnEnd {
        message: Box::new(Message::Assistant(answer)),
        tool_results: Vec::new(),
    }
}

fn prompt_end(text: &str) -> AgentEvent {
    AgentEvent::MessageEnd {
        message: Box::new(Message::User(UserMessage::new(text))),
    }
}

#[test]
fn a_refused_prompt_is_restored_to_the_empty_editor_as_a_draft() {
    let mut app = App::new(Theme::default());
    app.handle_agent(&prompt_end("a prompt the provider refuses"), Instant::now());
    app.handle_agent(&refused_turn(), Instant::now());
    assert_eq!(app.editor.text(), "a prompt the provider refuses");
}

#[test]
fn a_refused_prompt_goes_before_what_the_user_typed_since() {
    let mut app = App::new(Theme::default());
    app.handle_agent(&prompt_end("refused"), Instant::now());
    app.editor.set_text("typed during the run");
    app.handle_agent(&refused_turn(), Instant::now());
    assert_eq!(app.editor.text(), "refused\n\ntyped during the run");
}

#[test]
fn a_turn_without_the_refusal_flag_leaves_the_editor_alone() {
    let mut app = App::new(Theme::default());
    app.handle_agent(&prompt_end("answered"), Instant::now());
    app.handle_agent(
        &AgentEvent::TurnEnd {
            message: Box::new(Message::Assistant(AssistantMessage::default())),
            tool_results: Vec::new(),
        },
        Instant::now(),
    );
    assert!(app.editor.is_empty());
}

/// An image attached in the prompt is named by its file's path in the text (the editor expands its marker to the path on
/// submit, and the message sends the image the path names), so the draft keeps the path and the resend attaches the image.
#[test]
fn a_refused_prompt_keeps_the_path_of_its_image_in_the_draft() {
    let mut app = App::new(Theme::default());
    app.handle_agent(&prompt_end("look at /tmp/spidair-clipboard-1-1.png"), Instant::now());
    app.handle_agent(&refused_turn(), Instant::now());
    assert_eq!(app.editor.text(), "look at /tmp/spidair-clipboard-1-1.png");
}
