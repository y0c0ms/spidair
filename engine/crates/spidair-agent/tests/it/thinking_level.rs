//! The chosen thinking level and the request effort. The first request of a session fixes the effort (and the first one
//! after a compaction): later requests send the same `thinking` level, and a change of the chosen level does not reach
//! them (the RPC protocol and the TUI refuse or ask first, see `spidair_rpc::fixed_effort_refusal`). A resumed session keeps
//! the effort its conversation was sent with.

use std::sync::{Arc, Mutex};

use crate::common;

use common::{Mock, agent, text};
use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, LifecycleHook, fixed_request_thinking};
use spidair_types::{AssistantMessage, ContentBlock, Message, Model, StreamRequest, ThinkingLevel, UserMessage};

/// The text of a request's last message (the new user turn).
fn last_user_text(req: &StreamRequest) -> String {
    match req.messages.last() {
        Some(Message::User(user)) => user.content.text(),
        other => panic!("the last message is a user turn: {other:?}"),
    }
}

/// A request's messages as JSON, so two requests can be compared byte for byte.
fn wire(req: &StreamRequest) -> Vec<Value> {
    req.messages.iter().map(|m| json!(m)).collect()
}

#[tokio::test]
async fn the_first_request_fixes_the_effort_and_a_later_change_reaches_no_request() {
    let mock = Mock::new(vec![text("one"), text("two"), text("three")]);
    let agent = agent(&mock);
    agent.set_thinking(ThinkingLevel::Medium);
    agent.prompt(UserMessage::new("first")).await;
    assert_eq!(agent.request_thinking(), Some(ThinkingLevel::Medium));

    // The chosen level changes: the request effort does not, and the next user turn is the user's text alone.
    agent.set_thinking(ThinkingLevel::High);
    agent.prompt(UserMessage::new("second")).await;
    let (first, second) = (mock.request(0), mock.request(1));
    assert_eq!(second.thinking, ThinkingLevel::Medium, "the request effort is fixed");
    assert_eq!(last_user_text(&second), "second", "no text names the changed level");
    assert_eq!(
        wire(&second)[..wire(&first).len()],
        wire(&first)[..],
        "the messages before the new turn are the ones the first request sent"
    );
    // The answer records the level its request sent, which is how a resume finds the effort again.
    assert_eq!(fixed_request_thinking(&agent.messages()), Some(ThinkingLevel::Medium));

    agent.prompt(UserMessage::new("third")).await;
    let third = mock.request(2);
    assert_eq!(third.thinking, ThinkingLevel::Medium);
    assert_eq!(last_user_text(&third), "third");
}

#[tokio::test]
async fn a_changed_level_reaches_the_next_request_of_a_responses_model_that_takes_updates() {
    let model = Model {
        api: "openai-responses".into(),
        reasoning: true,
        compat: Some(json!({"supportsMidConvoEffort": true})),
        ..Model::default()
    };
    let mock = Mock::new(vec![text("one"), text("two")]);
    let agent = Agent::new(AgentConfig::new(mock.clone(), model));
    agent.set_thinking(ThinkingLevel::High);
    agent.prompt(UserMessage::new("first")).await;
    agent.set_thinking(ThinkingLevel::Low);
    agent.prompt(UserMessage::new("second")).await;
    assert_eq!(mock.request(0).thinking, ThinkingLevel::High);
    assert_eq!(
        mock.request(1).thinking,
        ThinkingLevel::Low,
        "the provider sends it as a configuration update"
    );
}

#[tokio::test]
async fn a_level_the_model_lacks_is_kept_as_the_choice_while_another_is_sent() {
    let mock = Mock::new(vec![text("one")]);
    let agent = agent(&mock);
    agent.set_thinking_as(ThinkingLevel::Xhigh, ThinkingLevel::High);
    agent.prompt(UserMessage::new("first")).await;
    assert_eq!(mock.request(0).thinking, ThinkingLevel::High);
    assert_eq!(agent.chosen_thinking(), ThinkingLevel::Xhigh);
    agent.set_thinking(ThinkingLevel::Low);
    assert_eq!(
        agent.chosen_thinking(),
        ThinkingLevel::Low,
        "the new choice replaces it"
    );
}

#[tokio::test]
async fn a_compaction_fixes_the_chosen_level_again() {
    let mock = Mock::new(vec![text("one"), text("two")]);
    let agent = agent(&mock);
    agent.set_thinking(ThinkingLevel::Medium);
    agent.prompt(UserMessage::new("first")).await;
    agent.set_thinking(ThinkingLevel::High);
    // A compaction rewrites the conversation: the next request is the cache rebuild, so it takes the chosen level.
    agent.replace_messages(vec![UserMessage::new("summary of the earlier turns").into()]);
    assert_eq!(agent.request_thinking(), None);
    agent.prompt(UserMessage::new("after")).await;
    let after = mock.request(1);
    assert_eq!(after.thinking, ThinkingLevel::High);
    assert_eq!(
        last_user_text(&after),
        "after",
        "no text names the level: the request already carries it"
    );
}

#[tokio::test]
async fn a_resumed_session_keeps_the_effort_its_conversation_was_sent_with() {
    let mock = Mock::new(vec![text("back")]);
    let agent: Agent = Agent::new(AgentConfig::new(mock.clone(), Model::default()));
    // The conversation was sent at medium, and the user chose high before the resume.
    let answer = AssistantMessage {
        content: vec![ContentBlock::text("earlier")],
        thinking_level: Some("medium".to_owned()),
        ..AssistantMessage::default()
    };
    let messages: Vec<Message> = vec![UserMessage::new("earlier question").into(), Message::Assistant(answer)];
    let effort = fixed_request_thinking(&messages);
    agent.replace_messages(messages);
    agent.set_request_thinking(effort);
    agent.set_thinking(ThinkingLevel::High);
    agent.prompt(UserMessage::new("resumed")).await;
    let resumed = mock.request(0);
    assert_eq!(resumed.thinking, ThinkingLevel::Medium);
    assert_eq!(
        last_user_text(&resumed),
        "resumed",
        "the chosen level is not sent as text"
    );
}

#[tokio::test]
async fn a_reply_records_the_request_settings_only_on_a_mid_convo_model() {
    let mid_convo = Model {
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        id: "claude-haiku-5-5".into(),
        reasoning: true,
        compat: Some(json!({"supportsMidConvoEffort": true})),
        ..Model::default()
    };
    let mock = Mock::new(vec![text("one")]);
    let agent = Agent::new(AgentConfig::new(mock.clone(), mid_convo.clone()));
    agent.prompt(UserMessage::new("first")).await;
    let settings = |messages: Vec<Message>| match messages.last() {
        Some(Message::Assistant(a)) => a.request_settings.clone(),
        other => panic!("an assistant reply: {other:?}"),
    };
    assert_eq!(
        settings(agent.messages()).as_deref(),
        spidair_provider::request_settings(&mid_convo, "", &agent.next_request_tools()).as_deref(),
        "the reply names the settings its request was sent with"
    );
    let plain = Agent::new(AgentConfig::new(Mock::new(vec![text("one")]), Model::default()));
    plain.prompt(UserMessage::new("first")).await;
    assert_eq!(
        settings(plain.messages()),
        None,
        "other models have no settings to record"
    );
}

/// A hook that maps the level once, at the fix: the session's effort is the mapped one, and a later change of what it
/// maps does not reach the requests.
struct Mapped(Mutex<ThinkingLevel>);

impl LifecycleHook for Mapped {
    fn request_thinking(&self, _base: ThinkingLevel) -> ThinkingLevel {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[tokio::test]
async fn a_request_effort_hook_is_read_once_when_the_effort_is_fixed() {
    let mock = Mock::new(vec![text("one"), text("two")]);
    let hook = Arc::new(Mapped(Mutex::new(ThinkingLevel::Low)));
    let mut cfg = AgentConfig::new(mock.clone(), Model::default());
    cfg.lifecycle_hooks = vec![hook.clone()];
    let agent = Agent::new(cfg);
    agent.set_thinking(ThinkingLevel::High);
    agent.prompt(UserMessage::new("first")).await;
    // The hook now maps to medium (an escalation): the request effort stays low until the next fix.
    *hook.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = ThinkingLevel::Medium;
    agent.prompt(UserMessage::new("second")).await;
    assert_eq!(mock.request(0).thinking, ThinkingLevel::Low);
    assert_eq!(mock.request(1).thinking, ThinkingLevel::Low);
    // The chosen level stays the user's; the requests send the effort the hook mapped (`cfg.thinking` is not overwritten).
    assert_eq!(last_user_text(&mock.request(1)), "second");
}
