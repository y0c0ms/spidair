//! `Agent::stop_after_turn`: the run ends after the turn's tool results, without another model request. The
//! `restart_engine` tool asks for it, so the hand-over to the new build cannot cut off a request in flight.

use std::sync::Arc;

use crate::common::{Mock, Reply, call, calls, drain, kind};
use serde_json::json;
use spidair_agent::{Agent, AgentConfig};
use spidair_types::{
    AgentEvent, BoxFuture, Message, Provider, Result, StopReason, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput,
    UserMessage,
};
use tokio::sync::Notify;

/// A tool whose call waits until the test lets it finish: the stop request is made while the batch runs.
struct Gated {
    gate: Arc<Notify>,
    entered: Arc<Notify>,
}

impl Tool for Gated {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: "gated".into(),
            description: "Waits until the test lets it finish.".into(),
            parameters: json!({"type": "object", "properties": {}}),
            ..Default::default()
        }
    }

    fn execute(&self, _id: String, _args: serde_json::Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.gate.notified().await;
            Ok(ToolOutcome::Done(ToolOutput::text("through")))
        })
    }
}

fn agent(mock: &Arc<Mock>, gated: Gated) -> Agent {
    let mut cfg = AgentConfig::new(Arc::clone(mock) as Arc<dyn Provider>, spidair_types::Model::default());
    cfg.system_prompt = "You are a test.".into();
    cfg.tools = vec![Arc::new(gated)];
    Agent::new(cfg)
}

#[tokio::test]
async fn a_stop_after_turn_ends_the_run_without_asking_the_model_again() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "gated", json!({}))]),
        Reply::Text("never asked".into()),
    ]);
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let agent = agent(
        &mock,
        Gated {
            gate: Arc::clone(&gate),
            entered: Arc::clone(&entered),
        },
    );
    let mut events = agent.subscribe();
    agent.start(UserMessage::new("hi"));
    // The tool is running, so the turn has asked the model once and not yet finished its batch.
    entered.notified().await;
    agent.stop_after_turn();
    gate.notify_one();
    agent.wait_idle().await;

    assert_eq!(mock.count(), 1, "the run ended without a second request");
    let seen = drain(&mut events);
    let kinds: Vec<String> = seen.iter().map(kind).collect();
    assert_eq!(kinds.last().map(String::as_str), Some("agent_settled"), "{kinds:?}");
    assert_eq!(
        kinds.iter().rev().nth(1).map(String::as_str),
        Some("agent_end"),
        "{kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|k| *k == "turn_start").count(),
        1,
        "one turn only: {kinds:?}"
    );
    // The run ends with its agent_end, then the settle the agent decides with it.
    assert!(
        matches!(seen.last(), Some(AgentEvent::AgentSettled { .. })),
        "the run settles last"
    );
    let Some(AgentEvent::AgentEnd { messages }) = seen.iter().rev().find(|e| matches!(e, AgentEvent::AgentEnd { .. }))
    else {
        panic!("the run has an agent_end")
    };
    // The turn's results are recorded before the run ends: the assistant call, then the tool's result.
    assert!(
        messages
            .iter()
            .any(|m| matches!(m, Message::ToolResult(r) if spidair_types::blocks_text(&r.content).contains("through"))),
        "the tool result is in the run: {messages:?}"
    );
    assert!(
        !messages
            .iter()
            .any(|m| matches!(m, Message::Assistant(a) if a.stop_reason == StopReason::Stop)),
        "no answer was asked for: {messages:?}"
    );
}

#[tokio::test]
async fn without_the_request_the_run_carries_on_to_the_next_turn() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "gated", json!({}))]),
        Reply::Text("the second answer".into()),
    ]);
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let agent = agent(
        &mock,
        Gated {
            gate: Arc::clone(&gate),
            entered: Arc::clone(&entered),
        },
    );
    agent.start(UserMessage::new("hi"));
    entered.notified().await;
    gate.notify_one();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the tool batch is followed by the model's next answer");
}
