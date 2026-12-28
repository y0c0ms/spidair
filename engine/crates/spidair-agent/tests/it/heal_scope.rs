//! Which refusals the self-heal may answer by changing the conversation, and what is left of a repair that did not help. A
//! 400 can be about the account, a header or the size of the request: a history that is fine must survive all of them.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::json;
use spidair_agent::{Agent, AgentConfig, AgentEvents, CompactOutcome, Compaction};
use spidair_types::{AgentEvent, BoxFuture, CancelToken, Error, LOCAL_SUMMARY, Message, Model, Result, UserMessage};
use tokio::sync::Notify;

use crate::common::{self, Mock, Reply, call, calls, text};

const NAMES_NOTHING: &str = "400 {\"type\":\"error\",\"error\":{\"message\":\"Could not process the request\"}}";

/// An agent whose first two turns are answered, then `then`.
async fn with_two_turns(then: Vec<Reply>) -> (Arc<Mock>, Agent) {
    let mock = Mock::new(vec![text("first answer"), text("second answer")]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    cfg.tools = vec![Arc::new(common::Echo)];
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("first question")).await;
    agent.prompt(UserMessage::new("second question")).await;
    for reply in then {
        mock.push(reply);
    }
    (mock, agent)
}

/// The text of every message the model sees.
fn conversation(agent: &Agent) -> String {
    let sent = agent.messages();
    format!("{sent:#?}")
}

fn assert_history_is_whole(agent: &Agent) {
    let text = conversation(agent);
    for part in ["first question", "first answer", "second question", "second answer"] {
        assert!(text.contains(part), "{part} is gone:\n{text}");
    }
    assert!(!text.contains(LOCAL_SUMMARY), "{text}");
}

/// How often the session was told to change what it holds.
fn changes_among(events: &[AgentEvent]) -> usize {
    let changes = |event: &&AgentEvent| {
        matches!(
            event,
            AgentEvent::SessionRepairs { .. } | AgentEvent::SessionCompaction { .. } | AgentEvent::SessionDrop { .. }
        )
    };
    events.iter().filter(changes).count()
}

fn session_changes(events: &mut AgentEvents) -> usize {
    changes_among(&common::drain(events))
}

#[tokio::test]
async fn a_refusal_that_is_not_about_the_content_leaves_the_history_alone() {
    for refusal in [
        "400 prompt is too long: 213462 tokens > 200000 maximum",
        "400 {\"type\":\"MissingSessionID\",\"message\":\"no session\"}",
        "400 {\"error\":{\"message\":\"output_config: Extra inputs are not permitted\"}}",
        "400 {\"error\":{\"message\":\"Your credit balance is too low to access the API\"}}",
    ] {
        let (mock, agent) = with_two_turns(Vec::new()).await;
        for _ in 0..6 {
            mock.push(Reply::Fail(refusal.into()));
        }
        let mut events = agent.subscribe();
        agent.prompt(UserMessage::new("third question")).await;
        assert_eq!(mock.count(), 3, "one request, no repair: {refusal}");
        assert_history_is_whole(&agent);
        assert_eq!(session_changes(&mut events), 0, "{refusal}");
    }
}

/// An error nobody knows yet takes the ladder. When no step helps, the conversation is as it was, here and in the session.
#[tokio::test]
async fn repairs_that_did_not_help_are_taken_back() {
    let (mock, agent) = with_two_turns(Vec::new()).await;
    // The request, then one with the turn before it as notes, then one with the local summary.
    for _ in 0..3 {
        mock.push(Reply::Fail(NAMES_NOTHING.into()));
    }
    let mut events = agent.subscribe();
    agent.prompt(UserMessage::new("third question")).await;
    assert_eq!(mock.count(), 5, "both repairs were tried");
    assert_history_is_whole(&agent);
    let told = common::drain(&mut events);
    assert_eq!(changes_among(&told), 0, "the session never heard of them");
    assert_eq!(
        common::run_error(&told).as_deref(),
        Some(
            "the provider refused the request (Could not process the request), and no repair of the history helped, so \
             nothing was changed. /compact summarises the history; /tree branches from an earlier entry. The session stays open."
        ),
        "the user is told the ways on"
    );

    mock.push(text("works again"));
    agent.prompt(UserMessage::new("fourth question")).await;
    assert_history_is_whole(&agent);
    assert!(conversation(&agent).contains("works again"));
}

#[tokio::test]
async fn a_repair_that_helped_is_recorded_once_it_is_accepted() {
    let (mock, agent) = with_two_turns(vec![Reply::Fail(NAMES_NOTHING.into()), text("ok")]).await;
    let mut events = agent.subscribe();
    agent.prompt(UserMessage::new("third question")).await;
    assert_eq!(mock.count(), 4);
    assert_eq!(session_changes(&mut events), 1);
    let text = conversation(&agent);
    assert!(
        text.contains("first answer") && !text.contains("second answer"),
        "{text}"
    );
}

/// A compaction that waits for its cancel, and tells when it was entered and when the cancel ended it.
#[derive(Default)]
struct Waits {
    entered: Notify,
    aborted: AtomicBool,
}
impl Compaction for Waits {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }
    fn compact<'a>(&'a self, _: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            self.entered.notify_one();
            cancel.cancelled().await;
            self.aborted.store(true, Ordering::SeqCst);
            Err(Error::Aborted)
        })
    }
}

#[tokio::test]
async fn an_esc_during_the_overflow_compaction_repairs_nothing() {
    let mock = Mock::new(vec![
        text("first answer"),
        text("second answer"),
        Reply::Fail("400 prompt is too long: 213462 tokens > 200000 maximum".into()),
        text("never sent"),
    ]);
    let mut cfg = AgentConfig::new(mock.clone(), common::model());
    let compaction = Arc::new(Waits::default());
    cfg.compaction = Some(compaction.clone());
    let agent = Agent::new(cfg);
    agent.prompt(UserMessage::new("first question")).await;
    agent.prompt(UserMessage::new("second question")).await;
    let run = agent.clone();
    let run = tokio::spawn(async move { run.prompt(UserMessage::new("third question")).await });
    tokio::time::timeout(Duration::from_secs(5), compaction.entered.notified())
        .await
        .expect("the overflow is compacted");
    agent.abort();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();
    assert!(
        compaction.aborted.load(Ordering::SeqCst),
        "the Esc ended the compaction"
    );
    assert_eq!(mock.count(), 3);
    assert_history_is_whole(&agent);
}

/// The provider had accepted the prompt: a later refusal must not take the prompt and the work after it away.
#[tokio::test]
async fn a_late_refusal_keeps_the_prompt_and_the_work_after_it() {
    let (mock, agent) = with_two_turns(vec![
        calls(vec![call("c1", "echo", json!({"text": "the work"}))]),
        Reply::Fail(NAMES_NOTHING.into()),
        text("ok"),
    ])
    .await;
    let mut events = agent.subscribe();
    agent.prompt(UserMessage::new("a\r\nb, as a bridge sends it")).await;
    assert_eq!(mock.count(), 5);
    let text = conversation(&agent);
    for part in ["as a bridge sends it", "the work", "ok"] {
        assert!(text.contains(part), "{part} is gone:\n{text}");
    }
    let mut dropped = false;
    while let Ok(event) = events.try_recv() {
        dropped |= matches!(event, AgentEvent::SessionDrop { .. });
    }
    assert!(!dropped);
}

/// A server that refuses a field of an old message names it in its own way, and an image with a bad header is content.
#[tokio::test]
async fn a_refusal_that_names_a_message_or_a_file_header_is_repaired() {
    for refusal in [
        "400 {\"error\":{\"message\":\"Unknown parameter: 'messages[2].reasoning_content'.\"}}",
        "400 {\"error\":{\"message\":\"Unknown parameter: 'input[3].foo'.\"}}",
        "400 {\"error\":{\"message\":\"invalid image header\"}}",
    ] {
        let (mock, agent) = with_two_turns(vec![Reply::Fail(refusal.into()), text("ok")]).await;
        agent.prompt(UserMessage::new("third question")).await;
        assert_eq!(mock.count(), 4, "repaired and sent again: {refusal}");
    }
    let (mock, agent) = with_two_turns(vec![Reply::Fail(
        "400 {\"error\":{\"message\":\"Unexpected value(s) for the `anthropic-beta` header.\"}}".into(),
    )])
    .await;
    agent.prompt(UserMessage::new("third question")).await;
    assert_eq!(mock.count(), 3, "a header of the request: nothing to repair");
    assert_history_is_whole(&agent);
}

/// Taking the local summary back restores the effort the session had fixed, else the next request rewrites the cache.
#[tokio::test]
async fn a_summary_that_is_taken_back_keeps_the_sessions_effort() {
    let (mock, agent) = with_two_turns(Vec::new()).await;
    agent.set_request_thinking(Some(spidair_types::ThinkingLevel::High));
    for _ in 0..3 {
        mock.push(Reply::Fail(NAMES_NOTHING.into()));
    }
    agent.prompt(UserMessage::new("third question")).await;
    assert_eq!(mock.count(), 5);
    assert_eq!(agent.request_thinking(), Some(spidair_types::ThinkingLevel::High));
}

/// A block repaired after the summary is named by its place in the summarised conversation. When all of it is taken
/// back, each message is where it was again.
#[tokio::test]
async fn a_repair_after_the_summary_is_taken_back_in_its_place() {
    let (mock, agent) = with_two_turns(vec![calls(vec![call("c1", "echo", json!({"word": "tool-says"}))])]).await;
    mock.push(Reply::Fail(NAMES_NOTHING.into()));
    mock.push(Reply::Fail(NAMES_NOTHING.into()));
    // Of the summarised conversation [summary, prompt, call, result]: the result.
    mock.push(Reply::Refuse(
        "400 {\"error\":{\"message\":\"Could not process the block\"}}".into(),
        spidair_types::Refusal {
            message: 3,
            block: Some(0),
        },
    ));
    mock.push(Reply::Fail(NAMES_NOTHING.into()));
    let mut events = agent.subscribe();
    agent.prompt(UserMessage::new("third question")).await;
    assert_eq!(mock.count(), 7, "three repairs were tried");
    assert_eq!(session_changes(&mut events), 0);
    assert_history_is_whole(&agent);
    let roles = common::roles(&agent.messages());
    assert_eq!(
        roles[..7],
        [
            "user",
            "assistant",
            "user",
            "assistant",
            "user",
            "assistant",
            "toolResult"
        ],
        "{roles:?}"
    );
    let result = common::result_of(&agent, "c1");
    assert!(common::result_text(&result).contains("tool-says"), "{result:?}");
}
