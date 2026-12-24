//! A run whose request overflowed the context window: compacted and retried once (Pi's overflow recovery). A second
//! overflow ends the run with its error; a model that opted out, a failing compaction and other errors end it at once.

use crate::common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{Mock, Reply, kind, model, text};
use spidair_agent::{Agent, AgentConfig, AgentEvents, CompactOutcome, Compaction, context_tokens};
use spidair_types::{AgentEvent, BoxFuture, CancelToken, Error, Message, Model, Result, StopReason, UserMessage};

const OVERFLOW: &str = "prompt is too long: 213462 tokens > 200000 maximum";
const NOTICE: &str = "context full: compacted 2 entries and retried";

/// Replaces the conversation with one summary message and counts the compactions. `fail` makes it fail; `opt_out` says
/// the model does not retry an overflow.
#[derive(Default)]
struct Summary {
    calls: AtomicUsize,
    fail: bool,
    opt_out: bool,
}

impl Compaction for Summary {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn overflow_retry(&self, _model: &Model) -> bool {
        !self.opt_out
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(Error::Session("disk full".to_owned()));
            }
            Ok(CompactOutcome {
                messages: vec![UserMessage::new("SUMMARY").into()],
                summary: "sum".to_owned(),
                tokens_before: context_tokens(messages),
                first_kept_entry_id: None,
            })
        })
    }
}

fn agent(mock: &Arc<Mock>, compaction: Option<Arc<Summary>>) -> Agent {
    let mut cfg = AgentConfig::new(mock.clone(), model());
    cfg.compaction = compaction.map(|c| c as Arc<dyn Compaction>);
    Agent::new(cfg)
}

fn user(text: &str) -> UserMessage {
    UserMessage::new(text)
}

/// The error text of the last assistant message of the conversation.
fn last_error(agent: &Agent) -> Option<String> {
    agent.messages().iter().rev().find_map(|m| match m {
        Message::Assistant(a) if a.stop_reason == StopReason::Error => a.error_message.clone(),
        _ => None,
    })
}

#[tokio::test]
async fn an_overflow_compacts_once_and_retries_with_the_replacement_and_a_notice() {
    let mock = Mock::new(vec![Reply::Fail(OVERFLOW.into()), text("answered")]);
    let compaction = Arc::new(Summary::default());
    let agent = agent(&mock, Some(compaction.clone()));
    agent.prompt(user("go")).await;

    assert_eq!(compaction.calls.load(Ordering::SeqCst), 1, "one compaction");
    assert_eq!(mock.count(), 2, "the overflowed request, then one retry");
    let retried = mock.request(1);
    assert!(
        retried
            .messages
            .iter()
            .any(|m| matches!(m, Message::User(u) if u.content.text() == "SUMMARY")),
        "the retry carries the replacement"
    );
    let notices: Vec<String> = agent
        .messages()
        .iter()
        .filter_map(|m| match m {
            Message::Custom(c) if c.custom_type == "overflow_retry" => Some(c.content.text()),
            _ => None,
        })
        .collect();
    assert_eq!(notices, [NOTICE], "one notice, saying how many entries were compacted");
    assert!(agent.is_idle());
    assert!(
        last_error(&agent).is_none(),
        "the retry's answer ends the run, not the overflow"
    );
}

/// Polls `events` until the run's `agent_end`; the `type` of each event before it.
async fn kinds_until_agent_end(mut events: AgentEvents) -> Vec<String> {
    let mut kinds = Vec::new();
    while let Some(ev) = events.recv().await {
        if matches!(ev, AgentEvent::AgentEnd { .. }) {
            break;
        }
        kinds.push(kind(&ev));
    }
    kinds
}

#[tokio::test]
async fn an_overflow_compaction_tells_the_listeners_the_conversation_was_compacted() {
    let mock = Mock::new(vec![Reply::Fail(OVERFLOW.into()), text("answered")]);
    let agent = agent(&mock, Some(Arc::new(Summary::default())));
    // The subscriber polls while the run goes on: the compaction waits for it.
    let poller = tokio::spawn(kinds_until_agent_end(agent.subscribe()));
    agent.prompt(user("go")).await;

    let kinds = poller.await.unwrap();
    assert_eq!(
        kinds.iter().filter(|k| *k == "compacted").count(),
        1,
        "one compaction, one event: {kinds:?}"
    );
}

#[tokio::test]
async fn a_second_overflow_ends_the_run_with_its_error() {
    let mock = Mock::new(vec![Reply::Fail(OVERFLOW.into()), Reply::Fail(OVERFLOW.into())]);
    let compaction = Arc::new(Summary::default());
    let agent = agent(&mock, Some(compaction.clone()));
    agent.prompt(user("go")).await;

    assert_eq!(compaction.calls.load(Ordering::SeqCst), 1, "no second compaction");
    assert_eq!(mock.count(), 2, "exactly one retry");
    assert!(agent.is_idle());
    assert_eq!(
        last_error(&agent).as_deref(),
        Some(OVERFLOW),
        "the run ends with the error"
    );
}

#[tokio::test]
async fn a_successful_response_resets_the_retry_for_the_next_overflow() {
    let mock = Mock::new(vec![
        Reply::Fail(OVERFLOW.into()),
        text("first"),
        Reply::Fail(OVERFLOW.into()),
        text("second"),
    ]);
    let compaction = Arc::new(Summary::default());
    let agent = agent(&mock, Some(compaction.clone()));
    agent.prompt(user("one")).await;
    agent.prompt(user("two")).await;

    assert_eq!(
        compaction.calls.load(Ordering::SeqCst),
        2,
        "each overflow after an answer is retried"
    );
    assert_eq!(mock.count(), 4);
    assert!(last_error(&agent).is_none());
}

#[tokio::test]
async fn a_model_that_opted_out_fails_at_once_without_compacting() {
    let mock = Mock::new(vec![Reply::Fail(OVERFLOW.into()), text("never sent")]);
    let compaction = Arc::new(Summary {
        opt_out: true,
        ..Summary::default()
    });
    let agent = agent(&mock, Some(compaction.clone()));
    agent.prompt(user("go")).await;

    assert_eq!(compaction.calls.load(Ordering::SeqCst), 0);
    assert_eq!(mock.count(), 1, "no retry");
    assert_eq!(last_error(&agent).as_deref(), Some(OVERFLOW));
}

#[tokio::test]
async fn a_failing_compaction_ends_the_run_with_the_overflow_error() {
    let mock = Mock::new(vec![Reply::Fail(OVERFLOW.into()), text("never sent")]);
    let compaction = Arc::new(Summary {
        fail: true,
        ..Summary::default()
    });
    let agent = agent(&mock, Some(compaction.clone()));
    agent.prompt(user("go")).await;

    assert_eq!(compaction.calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.count(), 1, "no retry without a compacted context");
    assert_eq!(last_error(&agent).as_deref(), Some(OVERFLOW));
}

#[tokio::test]
async fn an_overflow_without_a_compaction_is_not_retried() {
    let mock = Mock::new(vec![Reply::Fail(OVERFLOW.into()), text("never sent")]);
    let agent = agent(&mock, None);
    agent.prompt(user("go")).await;

    assert_eq!(mock.count(), 1);
    assert_eq!(last_error(&agent).as_deref(), Some(OVERFLOW));
}

#[tokio::test]
async fn other_errors_are_not_compacted() {
    let mock = Mock::new(vec![Reply::Fail("529 overloaded_error: Overloaded".into())]);
    let compaction = Arc::new(Summary::default());
    let agent = agent(&mock, Some(compaction.clone()));
    agent.prompt(user("go")).await;

    assert_eq!(compaction.calls.load(Ordering::SeqCst), 0);
    assert_eq!(mock.count(), 1);
}
