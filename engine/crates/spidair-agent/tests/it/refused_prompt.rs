//! A new prompt the provider refuses for its content is left out of the conversation with its response, so the prompt sent
//! again from the editor is the one user message the next request holds.

use crate::common::{Mock, Reply, kind, text};
use spidair_agent::{Agent, AgentConfig};
use spidair_types::{CustomMessage, Message, REFUSED_PROMPT_KEY, UserContent, UserMessage};

/// The provider's refusal of a request that carries a control character (the sanitize pass finds it in the new prompt).
const REFUSAL: &str = "400 {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"messages.2.content.0.text: contains a control character\"}}";

fn user_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::User(u) => Some(u.content.text()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_refused_new_prompt_is_not_in_the_next_request() {
    let mock = Mock::new(vec![
        text("earlier answer"),
        Reply::Fail(REFUSAL.to_owned()),
        text("answered"),
    ]);
    let agent = Agent::new(AgentConfig::new(mock.clone(), crate::common::model()));
    let mut events = agent.subscribe();

    agent.prompt(UserMessage::new("earlier")).await;
    agent.prompt(UserMessage::new("a soh \u{1} the user typed")).await;
    let conversation = agent.messages();
    assert_eq!(
        user_texts(&conversation),
        ["earlier"],
        "the refused prompt is left out of the conversation"
    );
    let Some(Message::Assistant(refused)) = conversation.last() else {
        panic!("the conversation ends with the first answer");
    };
    assert_eq!(refused.text(), "earlier answer");

    let mut kinds = Vec::new();
    while let Ok(ev) = events.try_recv() {
        kinds.push(kind(&ev));
    }
    assert!(
        kinds.iter().any(|k| k == "session_drop"),
        "the host is told to drop it: {kinds:?}"
    );

    agent.prompt(UserMessage::new("the edited prompt")).await;
    let sent = mock.request(2).messages;
    assert_eq!(
        user_texts(&sent),
        ["earlier", "the edited prompt"],
        "the next request holds the edited prompt once, and not the refused one"
    );
    assert!(
        sent.iter()
            .all(|m| !matches!(m, Message::User(u) if u.content.text().contains('\u{1}')))
    );
    assert!(
        agent
            .messages()
            .iter()
            .all(|m| !matches!(m, Message::Assistant(a) if a.extra.contains_key(REFUSED_PROMPT_KEY))),
        "no refused response stays in the conversation"
    );
}

/// What joined the refused prompt's turn (a background job's result, a notice) is not the prompt: the next request has it.
#[tokio::test]
async fn what_waited_with_a_refused_prompt_is_sent_with_the_next_one() {
    let mock = Mock::new(vec![
        text("earlier answer"),
        Reply::Fail(REFUSAL.to_owned()),
        text("answered"),
    ]);
    let agent = Agent::new(AgentConfig::new(mock.clone(), crate::common::model()));
    agent.prompt(UserMessage::new("earlier")).await;
    agent.notice(Message::Custom(CustomMessage {
        custom_type: "job_result".into(),
        content: UserContent::Text("the report".into()),
        ..CustomMessage::default()
    }));
    agent.prompt(UserMessage::new("a soh \u{1} the user typed")).await;
    agent.prompt(UserMessage::new("the edited prompt")).await;
    let sent = serde_json::to_string(&mock.request(2).messages).unwrap();
    assert_eq!(sent.matches("the report").count(), 1, "{sent}");
    assert!(!sent.contains('\u{1}') && !sent.contains("\\u0001"), "{sent}");
}
