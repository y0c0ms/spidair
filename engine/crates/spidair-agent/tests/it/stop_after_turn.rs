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

/// A notice for the model, as the host's cancelled restart gives it.
fn why() -> Message {
    UserMessage::new("the restart was cancelled").into()
}

/// The agent of a run that waits in its tool call, with the gate that lets the call finish.
async fn waiting_in_a_call(mock: &Arc<Mock>) -> (Agent, Arc<Notify>) {
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let agent = agent(
        mock,
        Gated {
            gate: Arc::clone(&gate),
            entered: Arc::clone(&entered),
        },
    );
    agent.start(UserMessage::new("hi"));
    entered.notified().await;
    (agent, gate)
}

/// A restart that was accepted and then cancelled left its task half-way: the run had ended for it, and nothing went on.
#[tokio::test]
async fn a_run_ended_for_nothing_goes_on_and_is_told_why() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "gated", json!({}))]),
        Reply::Text("went on".into()),
    ]);
    let (agent, gate) = waiting_in_a_call(&mock).await;
    agent.stop_after_turn();
    gate.notify_one();
    agent.wait_idle().await;
    assert_eq!(mock.count(), 1);
    agent.go_on_after_stop(why());
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the task goes on");
    assert!(format!("{:?}", mock.request(1).messages).contains("the restart was cancelled"));
    agent.go_on_after_stop(why());
    assert!(agent.is_idle(), "once: the run that went on ended by itself");
}

/// The restart is cancelled after the user has already sent something else: that run took the place of the one that was cut.
#[tokio::test]
async fn a_task_the_user_replaced_does_not_come_back() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "gated", json!({}))]),
        Reply::Text("the other task".into()),
        Reply::Text("never asked".into()),
    ]);
    let (agent, gate) = waiting_in_a_call(&mock).await;
    agent.stop_after_turn();
    gate.notify_one();
    agent.wait_idle().await;
    agent.prompt(UserMessage::new("do something else")).await;
    agent.go_on_after_stop(why());
    assert!(agent.is_idle());
    assert_eq!(mock.count(), 2);
}

/// An idle agent has no task to go on with: the cancelled restart costs no request.
#[tokio::test]
async fn an_idle_agent_stays_idle_when_the_stop_was_for_nothing() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "gated", json!({}))]),
        Reply::Text("the whole task".into()),
    ]);
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let agent = agent(
        &mock,
        Gated {
            gate: Arc::clone(&gate),
            entered,
        },
    );
    agent.stop_after_turn();
    agent.go_on_after_stop(why());
    assert!(agent.is_idle());
    // The request is taken back: the next task is not cut short by it.
    gate.notify_one();
    agent.prompt(UserMessage::new("hi")).await;
    assert_eq!(mock.count(), 2);
}

/// A stop asked of a run whose answer then failed ended the next task after its first tool call, without a word.
#[tokio::test]
async fn a_stop_asked_of_a_failed_run_does_not_end_the_next_one() {
    let answers = Arc::new(Notify::new());
    let mock = Mock::new(vec![
        Reply::Gate(Arc::clone(&answers), Box::new(Reply::Fail("overloaded".into()))),
        calls(vec![call("c1", "gated", json!({}))]),
        Reply::Text("the whole task".into()),
    ]);
    let gate = Arc::new(Notify::new());
    let gated = Gated {
        gate: Arc::clone(&gate),
        entered: Arc::default(),
    };
    let agent = agent(&mock, gated);
    agent.start(UserMessage::new("hi"));
    while mock.count() == 0 {
        tokio::task::yield_now().await;
    }
    agent.stop_after_turn();
    answers.notify_one();
    agent.wait_idle().await;
    gate.notify_one();
    agent.prompt(UserMessage::new("the next task")).await;
    assert_eq!(mock.count(), 3, "the tool call is followed by the model's answer");
}

/// A message given to an agent that stops for a restart is refused, so its sender can say so; it was dropped without a word.
#[tokio::test]
async fn a_stopping_agent_says_that_it_did_not_take_a_message() {
    let mock = Mock::new(vec![Reply::Text("one".into()), Reply::Text("two".into())]);
    let agent = agent(
        &mock,
        Gated {
            gate: Arc::default(),
            entered: Arc::default(),
        },
    );
    assert!(agent.start(UserMessage::new("before")));
    assert!(
        agent.steer_or_start(UserMessage::new("a steer")),
        "queued or started: taken"
    );
    agent.wait_idle().await;
    let (steering, follow_up) = agent.take_for_hand_over();
    let asked = mock.count();
    assert!(!agent.start(UserMessage::new("x")));
    assert!(!agent.steer_or_start(UserMessage::new("x")));
    agent.keep_running(steering, follow_up);
    assert_eq!(mock.count(), asked, "neither started a run");
}
