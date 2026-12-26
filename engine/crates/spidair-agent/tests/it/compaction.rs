//! Compaction wiring: `context_tokens`, auto-compaction when a run ends over the threshold, manual `Agent::compact`.
#![expect(clippy::unwrap_used, reason = "test helpers fail the test on misuse")]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use spidair_agent::{Agent, AgentConfig, AgentEvents, CompactOutcome, Compaction, context_tokens};
use spidair_types::{
    AssistantAccumulator, AssistantEvent, AssistantMessage, BoxFuture, CancelToken, Error, Message, Model, Provider,
    Result, StopReason, StreamRequest, ToolCall, UserMessage,
};
use tokio::sync::{Notify, mpsc};

use crate::common::Echo;

/// A provider whose answers report `tokens` input tokens; records every request; optionally waits on `gate` first.
#[derive(Default)]
struct Fake {
    tokens: AtomicU64,
    requests: Mutex<Vec<StreamRequest>>,
    gate: Option<Arc<Notify>>,
}

impl Fake {
    fn new(tokens: u64) -> Arc<Self> {
        Arc::new(Self {
            tokens: AtomicU64::new(tokens),
            ..Self::default()
        })
    }

    fn gated(tokens: u64, gate: Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            tokens: AtomicU64::new(tokens),
            gate: Some(gate),
            ..Self::default()
        })
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn request(&self, i: usize) -> StreamRequest {
        self.requests.lock().unwrap()[i].clone()
    }
}

/// The events of a one-text answer whose usage is `tokens` input tokens.
fn answer(model: &Model, tokens: u64) -> Vec<AssistantEvent> {
    let mut acc = AssistantAccumulator::new(model);
    let mut out = Vec::new();
    for ev in [
        AssistantEvent::Start,
        AssistantEvent::TextStart { content_index: 0 },
        AssistantEvent::TextDelta {
            content_index: 0,
            delta: "answer".into(),
        },
        AssistantEvent::TextEnd {
            content_index: 0,
            text_signature: None,
        },
    ] {
        acc.apply(&ev);
        out.push(ev);
    }
    let mut message = acc.into_message();
    message.usage.input = tokens;
    out.push(AssistantEvent::Done {
        reason: StopReason::Stop,
        message: Box::new(message),
    });
    out
}

impl Provider for Fake {
    fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let tokens = self.tokens.load(Ordering::SeqCst);
        let model = req.model.clone();
        self.requests.lock().unwrap().push(req);
        let gate = self.gate.clone();
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            if let Some(gate) = gate {
                gate.notified().await;
            }
            for ev in answer(&model, tokens) {
                let _ = tx.send(ev).await;
            }
        });
        rx
    }
}

/// The events of a response that asks for `calls` (`stopReason: toolUse`) with `tokens` input tokens.
fn tool_answer(model: &Model, calls: Vec<ToolCall>, tokens: u64) -> Vec<AssistantEvent> {
    let mut acc = AssistantAccumulator::new(model);
    let mut out = vec![AssistantEvent::Start];
    for (i, c) in calls.into_iter().enumerate() {
        out.push(AssistantEvent::ToolCallStart {
            content_index: i,
            id: c.id.clone(),
            name: c.name.clone(),
        });
        out.push(AssistantEvent::ToolCallEnd {
            content_index: i,
            tool_call: c,
        });
    }
    for ev in &out {
        acc.apply(ev);
    }
    let mut message = acc.into_message();
    message.usage.input = tokens;
    message.stop_reason = StopReason::ToolUse;
    out.push(AssistantEvent::Done {
        reason: StopReason::ToolUse,
        message: Box::new(message),
    });
    out
}

/// A provider that plays `script` in order: each entry is the tool calls of one response (none: a text answer) and
/// its input tokens. Records every request.
#[derive(Default)]
struct Turns {
    script: Mutex<VecDeque<(Vec<ToolCall>, u64)>>,
    requests: Mutex<Vec<StreamRequest>>,
}

impl Turns {
    fn new(script: Vec<(Vec<ToolCall>, u64)>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn request(&self, i: usize) -> StreamRequest {
        self.requests.lock().unwrap()[i].clone()
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Provider for Turns {
    fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let (calls, tokens) = self.script.lock().unwrap().pop_front().unwrap_or((Vec::new(), 0));
        let model = req.model.clone();
        self.requests.lock().unwrap().push(req);
        let events = if calls.is_empty() {
            answer(&model, tokens)
        } else {
            tool_answer(&model, calls, tokens)
        };
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            for ev in events {
                let _ = tx.send(ev).await;
            }
        });
        rx
    }
}

/// A compaction that records each call (the message count it saw) and replies with a fixed replacement, or fails.
/// `each_response` sets `checks_each_response`; `measured` makes `tokens` return that count instead of the default.
struct Recording {
    threshold: Option<u64>,
    replacement: Vec<Message>,
    fail: bool,
    each_response: bool,
    measured: Option<u64>,
    calls: AtomicUsize,
    seen: Mutex<Vec<usize>>,
}

impl Recording {
    fn new(threshold: Option<u64>) -> Arc<Self> {
        Self::with(threshold, false)
    }

    fn failing(threshold: Option<u64>) -> Arc<Self> {
        Self::with(threshold, true)
    }

    fn with(threshold: Option<u64>, fail: bool) -> Arc<Self> {
        Self::build(threshold, fail, false, None)
    }

    /// Checks the threshold after every model response.
    fn each_response(threshold: u64) -> Arc<Self> {
        Self::build(Some(threshold), false, true, None)
    }

    /// Measures the threshold with `tokens` whatever the context usage is.
    fn measured(threshold: u64, tokens: u64) -> Arc<Self> {
        Self::build(Some(threshold), false, false, Some(tokens))
    }

    fn build(threshold: Option<u64>, fail: bool, each_response: bool, measured: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            threshold,
            replacement: vec![UserMessage::new("SUMMARY").into()],
            fail,
            each_response,
            measured,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Compaction for Recording {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        self.threshold
    }

    fn checks_each_response(&self) -> bool {
        self.each_response
    }

    fn tokens(&self, messages: &[Message]) -> u64 {
        self.measured.unwrap_or_else(|| context_tokens(messages))
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen.lock().unwrap().push(messages.len());
            if self.fail {
                return Err(Error::Session("disk full".to_owned()));
            }
            Ok(CompactOutcome {
                messages: self.replacement.clone(),
                summary: "sum".to_owned(),
                tokens_before: context_tokens(messages),
                first_kept_entry_id: None,
            })
        })
    }
}

/// A compaction with the trait's defaults for the check schedule and the count: it has only a threshold and compacts
/// to one summary message.
struct Defaults {
    threshold: u64,
    calls: AtomicUsize,
}

impl Compaction for Defaults {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        Some(self.threshold)
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(CompactOutcome {
                messages: vec![UserMessage::new("SUMMARY").into()],
                summary: "sum".to_owned(),
                tokens_before: context_tokens(messages),
                first_kept_entry_id: None,
            })
        })
    }
}

fn model() -> Model {
    Model {
        id: "fake-1".into(),
        api: "fake".into(),
        provider: "fake".into(),
        max_tokens: 1000,
        ..Model::default()
    }
}

fn agent_with(provider: Arc<Fake>, compaction: Option<Arc<Recording>>) -> Agent {
    let mut cfg = AgentConfig::new(provider, model());
    cfg.job_tool = false;
    cfg.compaction = compaction.map(|c| c as Arc<dyn Compaction>);
    Agent::new(cfg)
}

fn user(text: &str) -> UserMessage {
    UserMessage::new(text)
}

#[test]
fn context_tokens_sums_the_last_assistant_usage() {
    assert_eq!(context_tokens(&[]), 0);
    assert_eq!(context_tokens(&[user("hi").into()]), 0);
    let usage = |input, output, cache_read, cache_write| {
        let mut a = AssistantMessage::default();
        a.usage.input = input;
        a.usage.output = output;
        a.usage.cache_read = cache_read;
        a.usage.cache_write = cache_write;
        Message::Assistant(a)
    };
    let messages = vec![
        usage(1, 2, 3, 4),
        user("again").into(),
        usage(10, 20, 30, 40),
        user("last").into(),
    ];
    assert_eq!(
        context_tokens(&messages),
        100,
        "the last assistant message counts, the earlier one does not"
    );
    assert_eq!(context_tokens(&[usage(0, 0, 0, 0), user("x").into()]), 0);
}

#[test]
fn context_tokens_passes_over_a_failed_response_without_usage() {
    let response = |stop_reason: StopReason, input: u64| {
        let mut message = AssistantMessage {
            stop_reason,
            ..AssistantMessage::default()
        };
        message.usage.input = input;
        Message::Assistant(message)
    };
    for failed in [StopReason::Error, StopReason::Aborted] {
        let conversation = [response(StopReason::Stop, 500), response(failed, 0)];
        assert_eq!(
            context_tokens(&conversation),
            500,
            "a compaction reports the size, not 0"
        );
        let conversation = [response(StopReason::Stop, 500), response(failed, 700)];
        assert_eq!(
            context_tokens(&conversation),
            700,
            "an aborted response that reported its usage counts"
        );
    }
    let unmetered = [response(StopReason::Stop, 500), response(StopReason::Stop, 0)];
    assert_eq!(
        context_tokens(&unmetered),
        0,
        "an answer without usage is the size as it was reported"
    );
}

#[tokio::test]
async fn auto_compaction_over_threshold_runs_once_and_next_request_carries_the_replacement() {
    let provider = Fake::new(500);
    let compaction = Recording::new(Some(100));
    let agent = agent_with(provider.clone(), Some(compaction.clone()));
    agent.prompt(user("hi")).await;
    assert_eq!(compaction.calls(), 1, "exactly one compaction when the run ends");
    assert_eq!(
        *compaction.seen.lock().unwrap(),
        vec![2],
        "it saw the run's user and assistant messages"
    );
    assert!(agent.is_idle());
    assert_eq!(agent.messages().len(), 1, "the agent holds the replacement");

    provider.tokens.store(0, Ordering::SeqCst);
    agent.prompt(user("next")).await;
    assert_eq!(provider.request_count(), 2);
    let second = provider.request(1);
    assert_eq!(second.messages.len(), 2, "replacement plus the new user message");
    assert!(
        serde_json::to_string(&second.messages).unwrap().contains("SUMMARY"),
        "the next request carries the replacement"
    );
    assert_eq!(compaction.calls(), 1, "under the threshold now: no further compaction");
}

/// An agent with the `echo` tool, for runs with tool-call responses.
fn loop_agent(provider: Arc<Turns>, compaction: Arc<Recording>) -> Agent {
    let mut cfg = AgentConfig::new(provider, model());
    cfg.job_tool = false;
    cfg.tools = vec![Arc::new(Echo)];
    cfg.compaction = Some(compaction as Arc<dyn Compaction>);
    Agent::new(cfg)
}

#[tokio::test]
async fn default_compaction_checks_only_when_the_run_ends() {
    // Two tool-call responses under the threshold, the final answer over it: one compaction, at the end.
    let provider = Turns::new(vec![
        (vec![ToolCall::new("c1", "echo", json!({}))], 10),
        (vec![ToolCall::new("c2", "echo", json!({}))], 10),
        (Vec::new(), 500),
    ]);
    let compaction = Recording::new(Some(100));
    let agent = loop_agent(provider.clone(), compaction.clone());
    agent.prompt(user("hi")).await;
    assert_eq!(provider.request_count(), 3, "two tool rounds and the answer");
    assert_eq!(compaction.calls(), 1, "the default checks only when the run ends");
    assert_eq!(
        *compaction.seen.lock().unwrap(),
        vec![6],
        "it saw the whole run: user, then assistant and tool result twice, then the answer"
    );
    assert_eq!(agent.messages().len(), 1, "the agent holds the replacement");
}

#[tokio::test]
async fn checks_each_response_compacts_inside_the_tool_loop() {
    // The first response (a tool call) is over the threshold: the compaction runs before the next request.
    let provider = Turns::new(vec![
        (vec![ToolCall::new("c1", "echo", json!({}))], 500),
        (Vec::new(), 10),
    ]);
    let compaction = Recording::each_response(100);
    let agent = loop_agent(provider.clone(), compaction.clone());
    agent.prompt(user("hi")).await;
    assert_eq!(compaction.calls(), 1, "one compaction, inside the run");
    assert_eq!(
        *compaction.seen.lock().unwrap(),
        vec![3],
        "it saw user, assistant with the tool call, and its tool result"
    );
    assert_eq!(provider.request_count(), 2);
    let second = provider.request(1);
    assert_eq!(
        second.messages.len(),
        1,
        "the next request carries only the replacement"
    );
    assert!(
        serde_json::to_string(&second.messages).unwrap().contains("SUMMARY"),
        "the next request carries the compaction summary"
    );
    assert_eq!(agent.messages().len(), 2, "the replacement and the final answer");
}

#[tokio::test]
async fn measured_tokens_decide_the_threshold() {
    // Small context usage, large measured count: compacts.
    let compaction = Recording::measured(100, 10_000);
    let agent = agent_with(Fake::new(10), Some(compaction.clone()));
    agent.prompt(user("hi")).await;
    assert_eq!(compaction.calls(), 1, "the measured count is over the threshold");

    // Large context usage, small measured count: does not compact.
    let compaction = Recording::measured(100, 5);
    let agent = agent_with(Fake::new(500), Some(compaction.clone()));
    agent.prompt(user("hi")).await;
    assert_eq!(compaction.calls(), 0, "the measured count is under the threshold");
    assert_eq!(agent.messages().len(), 2, "conversation unchanged");
}

#[tokio::test]
async fn the_default_count_is_the_context_usage_of_the_conversation() {
    let compaction = Arc::new(Defaults {
        threshold: 100,
        calls: AtomicUsize::new(0),
    });
    let mut cfg = AgentConfig::new(Fake::new(500), model());
    cfg.job_tool = false;
    cfg.compaction = Some(compaction.clone() as Arc<dyn Compaction>);
    let agent = Agent::new(cfg);
    agent.prompt(user("hi")).await;
    assert_eq!(
        compaction.calls.load(Ordering::SeqCst),
        1,
        "the last response's context usage is over the threshold"
    );
}

#[tokio::test]
async fn the_default_schedule_checks_only_when_the_run_ends() {
    // The tool-call response is over the threshold, the final answer under it: nothing compacts inside the run.
    let provider = Turns::new(vec![
        (vec![ToolCall::new("c1", "echo", json!({}))], 500),
        (Vec::new(), 10),
    ]);
    let compaction = Arc::new(Defaults {
        threshold: 100,
        calls: AtomicUsize::new(0),
    });
    let mut cfg = AgentConfig::new(provider.clone(), model());
    cfg.job_tool = false;
    cfg.tools = vec![Arc::new(Echo)];
    cfg.compaction = Some(compaction.clone() as Arc<dyn Compaction>);
    let agent = Agent::new(cfg);
    agent.prompt(user("hi")).await;
    assert_eq!(provider.request_count(), 2, "one tool round and the answer");
    assert_eq!(
        compaction.calls.load(Ordering::SeqCst),
        0,
        "the default checks the threshold only when the run ends, and the run ends under it"
    );
}

#[tokio::test]
async fn a_count_equal_to_the_threshold_does_not_compact() {
    let compaction = Recording::measured(100, 100);
    let agent = agent_with(Fake::new(10), Some(compaction.clone()));
    agent.prompt(user("hi")).await;
    assert_eq!(
        compaction.calls(),
        0,
        "the count must exceed the threshold, not reach it"
    );
    assert_eq!(agent.messages().len(), 2, "conversation unchanged");
}

#[tokio::test]
async fn auto_compaction_waits_until_queued_messages_are_drained() {
    let provider = Fake::new(500);
    let compaction = Recording::new(Some(100));
    let agent = agent_with(provider.clone(), Some(compaction.clone()));
    agent.start(user("hi"));
    agent.follow_up(user("more"));
    agent.wait_idle().await;
    assert_eq!(provider.request_count(), 2, "the follow-up made a second turn");
    assert_eq!(compaction.calls(), 1, "compacted once, when the queue was empty");
    assert_eq!(*compaction.seen.lock().unwrap(), vec![4]);
}

#[tokio::test]
async fn no_auto_compaction_under_threshold_or_without_one() {
    let provider = Fake::new(500);
    let under = Recording::new(Some(1000));
    let agent = agent_with(provider.clone(), Some(under.clone()));
    agent.prompt(user("hi")).await;
    assert_eq!(under.calls(), 0);
    assert_eq!(agent.messages().len(), 2, "conversation unchanged");

    let never = Recording::new(None);
    let agent = agent_with(provider.clone(), Some(never.clone()));
    agent.prompt(user("hi")).await;
    assert_eq!(never.calls(), 0, "threshold None: never automatic");
    assert_eq!(agent.messages().len(), 2);

    let agent = agent_with(provider, None);
    agent.prompt(user("hi")).await;
    assert_eq!(agent.messages().len(), 2);
}

#[tokio::test]
async fn manual_compact_returns_the_outcome_and_replaces_messages() {
    let provider = Fake::new(500);
    let compaction = Recording::new(None);
    let agent = agent_with(provider, Some(compaction.clone()));
    agent.prompt(user("hi")).await;
    let outcome = agent.compact().await.unwrap();
    assert_eq!(compaction.calls(), 1);
    assert_eq!(outcome.summary, "sum");
    assert_eq!(outcome.tokens_before, 500);
    assert_eq!(outcome.first_kept_entry_id, None);
    assert_eq!(outcome.messages.len(), 1);
    assert_eq!(agent.messages().len(), 1, "messages replaced with the outcome's");
    assert!(agent.is_idle());
}

#[tokio::test]
async fn manual_compact_fails_when_busy_or_unconfigured() {
    let gate = Arc::new(Notify::new());
    let provider = Fake::gated(500, gate.clone());
    let compaction = Recording::new(None);
    let agent = agent_with(provider, Some(compaction.clone()));
    agent.start(user("hi"));
    assert!(!agent.is_idle());
    let busy = agent.compact().await;
    assert!(matches!(busy, Err(Error::Session(_))), "busy agent refuses: {busy:?}");
    assert_eq!(compaction.calls(), 0);
    gate.notify_one();
    agent.wait_idle().await;

    let agent = agent_with(Fake::new(500), None);
    let none = agent.compact().await;
    assert!(
        matches!(none, Err(Error::Config(_))),
        "no compaction configured: {none:?}"
    );
    assert!(agent.is_idle(), "a refused compaction leaves the agent idle");
}

/// Polls `events` until the run's `agent_end`; true when one came.
async fn ends_with_agent_end(mut events: AgentEvents) -> bool {
    while let Some(ev) = events.recv().await {
        if matches!(ev, spidair_types::AgentEvent::AgentEnd { .. }) {
            return true;
        }
    }
    false
}

/// Polls `events` until the agent drops them, counting the `message_end` events.
async fn count_message_ends(mut events: AgentEvents, counter: Arc<AtomicUsize>) {
    while let Some(ev) = events.recv().await {
        if matches!(ev, spidair_types::AgentEvent::MessageEnd { .. }) {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[tokio::test]
async fn failing_auto_compaction_does_not_fail_the_run() {
    let provider = Fake::new(500);
    let compaction = Recording::failing(Some(100));
    let agent = agent_with(provider.clone(), Some(compaction.clone()));
    // The subscriber polls while the run goes on: the compaction barrier waits for it.
    let poller = tokio::spawn(ends_with_agent_end(agent.subscribe()));
    agent.prompt(user("hi")).await;
    assert_eq!(compaction.calls(), 1);
    assert_eq!(agent.messages().len(), 2, "the conversation is unchanged");
    assert!(agent.is_idle());
    assert!(poller.await.unwrap(), "the run ended normally");
    let reply = agent.messages().pop().unwrap();
    assert!(matches!(reply, Message::Assistant(a) if a.stop_reason == StopReason::Stop));
}

#[tokio::test]
async fn auto_compaction_waits_for_a_slow_subscriber_to_poll() {
    let provider = Fake::new(500);
    let compaction = Recording::new(Some(100));
    let agent = agent_with(provider.clone(), Some(compaction.clone()));
    let mut events = agent.subscribe();
    let run = tokio::spawn({
        let agent = agent.clone();
        async move { agent.prompt(user("hi")).await }
    });
    // The subscriber has not polled anything: the run cannot pass the barrier, so no compaction starts.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(compaction.calls(), 0, "compaction waits for the slow subscriber");
    assert!(!run.is_finished(), "the run is held at the barrier");
    // Polling now yields the events emitted before the barrier, both MessageEnd events included.
    let mut message_ends = 0;
    while let Some(ev) = events.recv().await {
        match ev {
            spidair_types::AgentEvent::MessageEnd { .. } => message_ends += 1,
            spidair_types::AgentEvent::AgentEnd { .. } => break,
            _ => {}
        }
    }
    assert_eq!(
        message_ends, 2,
        "the user and the assistant message, before the compaction"
    );
    run.await.unwrap();
    assert_eq!(compaction.calls(), 1);
    assert!(agent.is_idle());
}

#[tokio::test]
async fn abort_while_waiting_for_a_slow_subscriber_skips_the_compaction() {
    let provider = Fake::new(500);
    let compaction = Recording::new(Some(100));
    let agent = agent_with(provider.clone(), Some(compaction.clone()));
    // Never polled until the abort: the run waits at the barrier.
    let _events = agent.subscribe();
    let run = tokio::spawn({
        let agent = agent.clone();
        async move { agent.prompt(user("hi")).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!run.is_finished(), "the run is held at the barrier");
    agent.abort();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("abort releases the barrier")
        .unwrap();
    assert_eq!(compaction.calls(), 0, "a cancelled run starts no compaction");
    assert!(agent.is_idle());
}

#[tokio::test]
async fn dropped_subscriber_does_not_block_auto_compaction() {
    let provider = Fake::new(500);
    let compaction = Recording::new(Some(100));
    let agent = agent_with(provider.clone(), Some(compaction.clone()));
    drop(agent.subscribe());
    tokio::time::timeout(Duration::from_secs(5), agent.prompt(user("hi")))
        .await
        .expect("a dropped subscriber must not hold the run");
    assert_eq!(compaction.calls(), 1);
}

#[tokio::test]
async fn manual_compact_waits_for_a_polling_subscriber_which_saw_every_earlier_event() {
    let provider = Fake::new(500);
    let compaction = Recording::new(None);
    let agent = agent_with(provider.clone(), Some(compaction.clone()));
    let message_ends = Arc::new(AtomicUsize::new(0));
    let events = agent.subscribe();
    agent.prompt(user("hi")).await;
    let run = tokio::spawn({
        let agent = agent.clone();
        async move { agent.compact().await }
    });
    // The subscriber has not polled anything: the compaction is held at the barrier.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(compaction.calls(), 0, "compaction waits for the subscriber");
    assert!(!run.is_finished(), "compact() is held at the barrier");
    let collector = tokio::spawn(count_message_ends(events, message_ends.clone()));
    let outcome = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("compaction completes with a polling subscriber")
        .unwrap()
        .unwrap();
    assert_eq!(outcome.summary, "sum");
    assert_eq!(
        message_ends.load(Ordering::SeqCst),
        2,
        "the subscriber counted every MessageEnd emitted before the compaction"
    );
    assert_eq!(compaction.calls(), 1);
    assert!(agent.is_idle());
    collector.abort();
}

#[tokio::test]
async fn compaction_without_subscribers_does_not_wait() {
    let provider = Fake::new(500);
    let compaction = Recording::new(Some(100));
    let agent = agent_with(provider.clone(), Some(compaction.clone()));
    tokio::time::timeout(Duration::from_secs(5), agent.prompt(user("hi")))
        .await
        .expect("auto compaction with no subscriber does not wait");
    assert_eq!(compaction.calls(), 1);
    tokio::time::timeout(Duration::from_secs(5), agent.compact())
        .await
        .expect("manual compaction with no subscriber does not wait")
        .unwrap();
    assert_eq!(compaction.calls(), 2);
}
