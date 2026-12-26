//! `compact` (manual compaction) and `set_auto_compaction`: the outcome, the busy and not-configured errors, and
//! `isCompacting` while a compaction runs. The host's `Compaction` is a fake here (the real one writes the session).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, CompactOutcome, Compaction};
use spidair_types::{BoxFuture, CancelToken, Error, Message, Model, Result, UserMessage};

use super::harness::{Hang, Rig, start, start_model};

/// Returns a fixed outcome at once and replaces the conversation with its one-message summary.
struct Summarise;

impl Compaction for Summarise {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, _messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async {
            Ok(CompactOutcome {
                messages: vec![Message::User(UserMessage::new("the summary"))],
                summary: "the summary".into(),
                tokens_before: 1234,
                first_kept_entry_id: Some("entry-7".into()),
            })
        })
    }
}

/// Stays open until it is cancelled (by `abort` or the shutdown), then fails as an aborted compaction does.
struct UntilCancelled;

impl Compaction for UntilCancelled {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, _messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            cancel.cancelled().await;
            Err(Error::Aborted)
        })
    }
}

/// A rig whose agent has `compaction` configured and runs on a provider that stays open until aborted.
fn rig_with(compaction: Option<Arc<dyn Compaction>>) -> Rig {
    let model = start_model("http://unused.invalid");
    let mut cfg = AgentConfig::new(Arc::new(Hang), model);
    cfg.compaction = compaction;
    start(Agent::new(cfg), "http://unused.invalid", None)
}

/// The response answering `id`; other lines (such as `get_state`'s) are skipped.
async fn response_to(rig: &mut Rig, id: &str) -> Value {
    loop {
        let line = rig.client.next().await;
        if line["type"] == "response" && line["id"] == id {
            return line;
        }
    }
}

#[tokio::test]
async fn compact_answers_the_outcome_as_pi_does() {
    let mut rig = rig_with(Some(Arc::new(Summarise)));
    let reply = rig.client.call(r#"{"id":"c1","type":"compact"}"#).await;
    assert_eq!(
        reply,
        json!({"id": "c1", "type": "response", "command": "compact", "success": true, "data": {
            "summary": "the summary",
            "firstKeptEntryId": "entry-7",
            "tokensBefore": 1234
        }})
    );
    // The agent continues from the replacement conversation.
    assert_eq!(rig.agent.messages().len(), 1);
}

#[tokio::test]
async fn compact_reports_is_compacting_until_it_ends_and_abort_cancels_it() {
    let mut rig = rig_with(Some(Arc::new(UntilCancelled)));
    rig.client.send(r#"{"id":"c1","type":"compact"}"#).await;
    // The command loop is not held by the compaction: `get_state` answers while it runs.
    let state = rig.client.call(r#"{"id":"s1","type":"get_state"}"#).await;
    assert_eq!(state["data"]["isCompacting"], true);

    rig.client.send(r#"{"id":"a1","type":"abort"}"#).await;
    let failed = response_to(&mut rig, "c1").await;
    assert_eq!(failed["success"], false);
    assert_eq!(failed["command"], "compact");
    assert_eq!(failed["error"], "aborted");
    assert_eq!(response_to(&mut rig, "a1").await["success"], true);

    let state = rig.client.call(r#"{"id":"s2","type":"get_state"}"#).await;
    assert_eq!(state["data"]["isCompacting"], false);
}

#[tokio::test]
async fn compact_while_a_run_is_active_fails() {
    let mut rig = rig_with(Some(Arc::new(Summarise)));
    let started = rig
        .client
        .call(r#"{"id":"p1","type":"prompt","message":"hello"}"#)
        .await;
    assert_eq!(started["success"], true);

    rig.client.send(r#"{"id":"c1","type":"compact"}"#).await;
    // The run's events may come first: the reply is found by id.
    let reply = response_to(&mut rig, "c1").await;
    assert_eq!(
        reply,
        json!({"id": "c1", "type": "response", "command": "compact", "success": false,
               "error": "compact is not available: the agent is busy"})
    );
    rig.client.send(r#"{"id":"a1","type":"abort"}"#).await;
    rig.client.read_until(|v| v["id"] == "a1").await;
}

#[tokio::test]
async fn compact_without_a_configured_compaction_fails() {
    let mut rig = rig_with(None);
    let reply = rig.client.call(r#"{"id":"c1","type":"compact"}"#).await;
    assert_eq!(
        reply,
        json!({"id": "c1", "type": "response", "command": "compact", "success": false,
               "error": "compact is not available: no compaction is configured"})
    );
}

#[tokio::test]
async fn compact_rejects_custom_instructions_it_cannot_apply() {
    let mut rig = rig_with(Some(Arc::new(Summarise)));
    let reply = rig
        .client
        .call(r#"{"id":"c1","type":"compact","customInstructions":"focus on tests"}"#)
        .await;
    assert_eq!(reply["success"], false);
    assert_eq!(
        reply["error"],
        "compact: customInstructions is not supported by the spidair engine yet"
    );
}

#[tokio::test]
async fn set_auto_compaction_is_refused_with_the_settings_reason() {
    let mut rig = rig_with(Some(Arc::new(Summarise)));
    let reply = rig
        .client
        .call(r#"{"id":"s1","type":"set_auto_compaction","enabled":false}"#)
        .await;
    assert_eq!(
        reply["error"],
        "set_auto_compaction is not supported over RPC: automatic compaction is set in the compaction settings"
    );
}

/// A compaction that ends when it is told to.
struct Gated(Arc<tokio::sync::Notify>);

impl Compaction for Gated {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            self.0.notified().await;
            Ok(CompactOutcome {
                messages: messages.to_vec(),
                summary: "s".into(),
                tokens_before: 1,
                first_kept_entry_id: None,
            })
        })
    }
}

/// A run takes the queue when it ends, a compaction does not: the prompt was answered `queued` and never ran.
#[tokio::test]
async fn a_prompt_queued_behind_a_compaction_runs_when_it_ends() {
    let mock =
        spidair_testkit::mock_anthropic::MockAnthropic::start(vec![spidair_testkit::mock_anthropic::Reply::Text(
            "answered".into(),
        )])
        .await;
    let model = start_model(&mock.base_url());
    let gate = Arc::new(tokio::sync::Notify::new());
    let mut cfg = AgentConfig::new(super::harness::real_provider(&model), model);
    cfg.compaction = Some(Arc::new(Gated(Arc::clone(&gate))));
    let mut rig = start(Agent::new(cfg), &mock.base_url(), None);
    rig.client.send(r#"{"id":"c1","type":"compact"}"#).await;
    while rig.agent.is_idle() {
        tokio::task::yield_now().await;
    }
    let prompt = r#"{"id":"p1","type":"prompt","message":"x","streamingBehavior":"followUp"}"#;
    rig.client.send(prompt).await;
    assert_eq!(response_to(&mut rig, "p1").await["data"]["disposition"], "queued");
    gate.notify_one();
    let settled = rig.client.read_until(|v| v["type"] == "agent_settled");
    tokio::time::timeout(std::time::Duration::from_secs(10), settled)
        .await
        .expect("the prompt runs");
    assert_eq!(mock.requests().len(), 1);
}

/// `compact` twice in one write, then an abort: the second is refused at once and the first goes on being reported. The
/// prompt queued behind it stays queued, as behind an aborted run: the abort was answered only after that prompt's run.
#[tokio::test]
async fn a_second_compact_is_refused_and_an_abort_starts_nothing() {
    let mock = spidair_testkit::mock_anthropic::MockAnthropic::start(Vec::new()).await;
    let model = start_model(&mock.base_url());
    let gate = Arc::new(tokio::sync::Notify::new());
    let mut cfg = AgentConfig::new(super::harness::real_provider(&model), model);
    cfg.compaction = Some(Arc::new(Gated(Arc::clone(&gate))));
    let mut rig = start(Agent::new(cfg), &mock.base_url(), None);
    rig.client
        .send("{\"id\":\"c1\",\"type\":\"compact\"}\n{\"id\":\"c2\",\"type\":\"compact\"}")
        .await;
    assert_eq!(response_to(&mut rig, "c2").await["success"], false);
    rig.client.send(r#"{"id":"s1","type":"get_state"}"#).await;
    assert_eq!(response_to(&mut rig, "s1").await["data"]["isCompacting"], true);
    let prompt = r#"{"id":"p1","type":"prompt","message":"x","streamingBehavior":"followUp"}"#;
    rig.client.send(prompt).await;
    assert_eq!(response_to(&mut rig, "p1").await["data"]["disposition"], "queued");
    rig.client.send(r#"{"id":"a1","type":"abort"}"#).await;
    gate.notify_one();
    assert_eq!(response_to(&mut rig, "a1").await["success"], true);
    assert!(rig.agent.is_idle(), "no run after the abort");
    assert_eq!(mock.requests().len(), 0);
}

/// Compacts when it is over 1000 tokens: enough to say that auto-compaction is on.
struct Automatic;

impl Compaction for Automatic {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        Some(1000)
    }

    fn compact<'a>(&'a self, _messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async { Err(Error::Aborted) })
    }
}

#[tokio::test]
async fn get_state_says_whether_the_agent_compacts_by_itself() {
    let auto: [(Option<Arc<dyn Compaction>>, bool); 3] = [
        (Some(Arc::new(Automatic)), true),
        (Some(Arc::new(Summarise)), false),
        (None, false),
    ];
    for (compaction, on) in auto {
        let mut rig = rig_with(compaction);
        let state = rig.client.call(r#"{"type":"get_state"}"#).await;
        assert_eq!(state["data"]["autoCompactionEnabled"], on, "{state}");
    }
}

/// A compaction that takes a while and cannot be stopped, as the write of its entry; `saved` once it is through.
struct Saves(Arc<AtomicBool>);

impl Compaction for Saves {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, messages: &'a [Message], _cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            self.0.store(true, Ordering::SeqCst);
            Ok(CompactOutcome {
                messages: messages.to_vec(),
                summary: "s".into(),
                tokens_before: 1,
                first_kept_entry_id: None,
            })
        })
    }
}

/// The process exits when `serve` returns: a client that goes away right after `compact` still finds the entry in the session.
#[tokio::test]
async fn a_compaction_asked_for_before_the_client_goes_away_is_saved_before_the_end() {
    let saved = Arc::new(AtomicBool::new(false));
    let mut rig = rig_with(Some(Arc::new(Saves(Arc::clone(&saved)))));
    // The answer to `get_state` finds no reader, so the output ends before the compaction does.
    rig.client
        .send("{\"id\":\"s1\",\"type\":\"get_state\"}\n{\"id\":\"c1\",\"type\":\"compact\"}")
        .await;
    drop(rig.client);
    let ended = tokio::time::timeout(std::time::Duration::from_secs(10), rig.serve)
        .await
        .expect("serve ends");
    assert!(matches!(ended, Ok(Err(_))), "the output is broken: {ended:?}");
    assert!(saved.load(Ordering::SeqCst), "the compaction was cut off");
}
