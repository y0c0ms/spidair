//! The chosen thinking level and the request effort. The first request of a session fixes the effort (and the first one
//! after a compaction): later requests send the same `thinking` level, and a change of the chosen level does not reach
//! them (the RPC protocol and the TUI refuse or ask first, see `spidair_rpc::level_refusal`). A resumed session keeps
//! the effort its conversation was sent with.

use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    let recorded = settings(agent.messages()).expect("a mid-convo reply records its settings");
    let digests: Vec<&str> = recorded.split('/').skip(1).collect();
    assert_eq!(digests.len(), 2, "a version, the system prompt, the tools: {recorded}");
    for digest in digests {
        assert!(
            digest.len() == 16 && digest.chars().all(|c| c.is_ascii_hexdigit()),
            "{recorded}"
        );
    }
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

/// A hook that maps nothing, and sets another level the first time it is asked: a change that comes in while the first
/// request's effort is being chosen.
struct ChangesOnce(Mutex<Option<Agent>>);

impl LifecycleHook for ChangesOnce {
    fn request_thinking(&self, base: ThinkingLevel) -> ThinkingLevel {
        let agent = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if let Some(agent) = agent {
            let accepted = agent.change_thinking(ThinkingLevel::High, |_, effort, _| effort);
            assert_eq!(accepted, Ok(()), "no request has fixed the effort yet");
        }
        base
    }
}

#[tokio::test]
async fn a_change_accepted_while_the_first_effort_is_chosen_is_the_one_sent() {
    let mock = Mock::new(vec![text("one")]);
    let hook = Arc::new(ChangesOnce(Mutex::new(None)));
    let mut cfg = AgentConfig::new(mock.clone(), Model::default());
    cfg.lifecycle_hooks = vec![hook.clone()];
    let agent = Agent::new(cfg);
    agent.set_thinking(ThinkingLevel::Medium);
    *hook.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(agent.clone());
    agent.prompt(UserMessage::new("first")).await;
    assert_eq!(mock.request(0).thinking, ThinkingLevel::High);
    assert_eq!(agent.request_thinking(), Some(ThinkingLevel::High));

    // Now it is fixed: the change that asks is told so and changes nothing.
    let refused = agent.change_thinking(ThinkingLevel::Low, |_, effort, before| Some((effort, before)));
    assert_eq!(refused, Err((Some(ThinkingLevel::High), ThinkingLevel::High)));
    assert_eq!(agent.config().thinking, ThinkingLevel::High);
}

/// On a model whose level change keeps its cache the fixed effort follows the change. Nothing else moves it: not a change
/// before the first request, not one on another model, and not the level in force chosen again (the effort can be the one a
/// hook mapped it to).
#[test]
fn a_change_moves_the_fixed_effort_only_where_it_keeps_the_cache() {
    use ThinkingLevel::{High, Low, Medium};
    for (keeps, effort, level, then) in [
        (true, Some(Medium), High, Some(High)),
        (true, None, High, None),
        (false, Some(Medium), High, Some(Medium)),
        (true, Some(Low), Medium, Some(Low)),
    ] {
        let model = Model {
            compat: Some(json!({"levelChangeKeepsCache": keeps})),
            ..Model::default()
        };
        let agent = Agent::new(AgentConfig::new(Mock::new(Vec::new()), model));
        agent.set_thinking(Medium);
        agent.set_request_thinking(effort);
        assert_eq!(agent.change_thinking(level, |_, _, _| None::<()>), Ok(()));
        assert_eq!(
            (agent.config().thinking, agent.request_thinking()),
            (level, then),
            "{keeps} {effort:?}"
        );
    }
}

/// The API refuses thinking behind an answer that called a tool without it: thinking goes on or off after the tool loop.
#[tokio::test]
async fn thinking_is_not_turned_on_or_off_in_the_middle_of_a_tool_loop() {
    use ThinkingLevel::{High, Low, Medium, Off};
    for (sent, then, in_loop) in [(Off, High, Off), (High, Off, High), (High, Medium, Medium)] {
        let mock = Mock::new(Vec::new());
        let mut model = common::model();
        model.reasoning = true;
        let agent = Agent::new(AgentConfig::new(mock.clone(), model));
        agent.set_thinking(sent);
        // The operator agrees to the change while the answer with the call is made.
        let switched = agent.clone();
        mock.push_fn(move |_| {
            switched.set_thinking(then);
            switched.set_request_thinking(Some(then));
            common::calls(vec![common::call("c1", "none", json!({}))])
        });
        mock.push(text("done"));
        mock.push(text("next"));
        agent.prompt(UserMessage::new("first")).await;
        agent.prompt(UserMessage::new("second")).await;
        let levels: Vec<ThinkingLevel> = (0..3).map(|i| mock.request(i).thinking).collect();
        assert_eq!(levels, [sent, in_loop, then], "{sent:?} to {then:?}");
    }
    // A model that always thinks sends "off" as its lowest level: nothing is turned on.
    let mock = Mock::new(vec![common::calls(vec![common::call("c1", "none", json!({}))])]);
    let mut model = common::model();
    model.reasoning = true;
    model.thinking_level_map = Some([("off".to_owned(), None)].into());
    let agent = Agent::new(AgentConfig::new(mock.clone(), model));
    let hook = agent.clone();
    agent.set_thinking(Off);
    mock.push_fn(move |_| {
        hook.set_request_thinking(Some(Low));
        common::calls(vec![common::call("c2", "none", json!({}))])
    });
    agent.prompt(UserMessage::new("first")).await;
    assert_eq!(mock.request(2).thinking, Low);
}

#[tokio::test]
async fn no_request_goes_out_while_requests_are_held_and_an_abort_does_not_wait() {
    let mock = Mock::new(vec![text("hi")]);
    let agent = agent(&mock);
    let held = agent.hold_requests().await;
    agent.start(UserMessage::new("go"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(mock.requests.lock().expect("lock").len(), 0);
    agent.abort();
    tokio::time::timeout(Duration::from_secs(5), agent.wait_idle())
        .await
        .expect("the abort ends the run while the requests are held");
    assert_eq!(mock.requests.lock().expect("lock").len(), 0);
    drop(held);
    agent.prompt(UserMessage::new("again")).await;
    assert_eq!(mock.requests.lock().expect("lock").len(), 1);
}
