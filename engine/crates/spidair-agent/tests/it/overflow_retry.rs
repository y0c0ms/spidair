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
    /// The first this many compactions fail (0: none); later ones succeed.
    fail_first: usize,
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
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if self.fail || call <= self.fail_first {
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

/// A compaction that failed once does not switch recovery off for the next prompt: the next overflow is compacted and
/// retried again.
#[tokio::test]
async fn a_failing_compaction_does_not_disable_recovery_for_the_next_prompt() {
    let mock = Mock::new(vec![
        Reply::Fail(OVERFLOW.into()),
        Reply::Fail(OVERFLOW.into()),
        text("recovered"),
    ]);
    let compaction = Arc::new(Summary {
        fail_first: 1,
        ..Summary::default()
    });
    let agent = agent(&mock, Some(compaction.clone()));
    agent.prompt(user("one")).await;
    assert_eq!(compaction.calls.load(Ordering::SeqCst), 1);
    assert_eq!(last_error(&agent).as_deref(), Some(OVERFLOW));
    agent.prompt(user("two")).await;
    assert_eq!(compaction.calls.load(Ordering::SeqCst), 2, "the next prompt retries");
    assert_eq!(mock.count(), 3, "overflow, overflow again, then the retry");
    assert!(last_error(&agent).is_none(), "{:?}", last_error(&agent));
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

/// [`Summary`] for a host whose compaction always finds a cut in the run's conversation (the headless guard).
struct AlwaysCuts(Summary);

impl Compaction for AlwaysCuts {
    fn threshold(&self, model: &Model) -> Option<u64> {
        self.0.threshold(model)
    }

    fn overflow_retry(&self, model: &Model) -> bool {
        self.0.overflow_retry(model)
    }

    fn recovers_overflow(&self) -> bool {
        true
    }

    fn compact<'a>(&'a self, messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        self.0.compact(messages, cancel)
    }
}

/// What each request of a run told the provider about an input that leaves no room for the answer: `true` asks for a refusal,
/// which only makes sense when that refusal is compacted and retried.
async fn overflow_recovery_of(replies: Vec<Reply>, compaction: Option<Arc<dyn Compaction>>) -> Vec<bool> {
    let mock = Mock::new(replies);
    let mut cfg = AgentConfig::new(mock.clone(), model());
    cfg.compaction = compaction;
    Agent::new(cfg).prompt(user("go")).await;
    (0..mock.count()).map(|i| mock.request(i).overflow_recovery).collect()
}

#[tokio::test]
async fn a_request_asks_to_be_refused_as_an_overflow_only_when_a_retry_follows() {
    let overflow_then_answer = || vec![Reply::Fail(OVERFLOW.into()), text("answered")];
    assert_eq!(
        overflow_recovery_of(overflow_then_answer(), Some(Arc::new(AlwaysCuts(Summary::default())))).await,
        [true, false],
        "the retry itself has no second one"
    );
    let opted_out = Summary {
        opt_out: true,
        ..Summary::default()
    };
    assert_eq!(
        overflow_recovery_of(vec![text("hi")], Some(Arc::new(AlwaysCuts(opted_out)))).await,
        [false],
        "the model's settings turn the retry off"
    );
    assert_eq!(
        overflow_recovery_of(vec![text("hi")], Some(Arc::new(Summary::default()))).await,
        [false],
        "a compaction that may find nothing to cut"
    );
    assert_eq!(
        overflow_recovery_of(vec![text("hi")], None).await,
        [false],
        "no compaction"
    );
}
