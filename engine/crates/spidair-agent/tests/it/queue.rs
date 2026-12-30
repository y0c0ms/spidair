//! The queues and an abort: a message queued while a tool call runs stays queued when the run is aborted, so the
//! aborted run never shows it as its own turn (the UI sends it as the next run). `QueueUpdate` reports the queues.

use std::sync::Arc;

use crate::common::{Mock, Reply, agent, call, calls, drain};
use serde_json::json;
use spidair_agent::{Agent, AgentConfig};
use spidair_types::{
    AgentEvent, BoxFuture, Message, Provider, Result, Tool, ToolContext, ToolDef, ToolOutcome, ToolOutput, UserMessage,
};
use tokio::sync::Notify;

/// A tool whose call waits until the test lets it finish. It ignores the cancel token, as a bash call that is already
/// running does until its process ends.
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

#[tokio::test]
async fn an_abort_during_a_tool_call_leaves_the_queued_steer_queued() {
    let mock = Mock::new(vec![
        calls(vec![call("c1", "gated", json!({}))]),
        Reply::Text("never asked".into()),
    ]);
    let (gate, entered) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let mut cfg = AgentConfig::new(Arc::clone(&mock) as Arc<dyn Provider>, spidair_types::Model::default());
    cfg.system_prompt = "You are a test.".into();
    cfg.tools = vec![Arc::new(Gated {
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
    })];
    let agent = Agent::new(cfg);
    let mut events = agent.subscribe();

    agent.start(UserMessage::new("hi"));
    // The tool is running: the operator queues a message and then presses Esc.
    entered.notified().await;
    agent.steer(UserMessage::new("queued"));
    agent.abort();
    gate.notify_one();
    agent.wait_idle().await;

    assert_eq!(mock.count(), 1, "the aborted run asked the model once only");
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|e| matches!(
            e,
            AgentEvent::QueueUpdate { steering, .. } if steering.iter().map(String::as_str).eq(["queued"])
        )),
        "the queue is reported while the message waits"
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
    assert!(
        !messages
            .iter()
            .any(|m| matches!(m, Message::User(u) if u.content.text() == "queued")),
        "the queued message did not join the aborted run: {messages:?}"
    );
    assert_eq!(
        agent.clear_queues(),
        (vec!["queued".to_owned()], Vec::new()),
        "still queued, for the next run"
    );
}

/// The queue updates among `events`: the steering and follow-up texts of each.
fn queue_updates(events: &[AgentEvent]) -> Vec<(Vec<String>, Vec<String>)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::QueueUpdate { steering, follow_up } => Some((steering.clone(), follow_up.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn clear_queues_announces_a_cleared_queue_and_nothing_when_no_queue_held_a_message() {
    let agent = agent(&Mock::new(Vec::new()));
    let mut rx = agent.subscribe();

    agent.steer(UserMessage::new("steer one"));
    drain(&mut rx);
    assert_eq!(agent.clear_queues(), (vec!["steer one".to_owned()], Vec::new()));
    assert_eq!(
        queue_updates(&drain(&mut rx)),
        vec![(Vec::<String>::new(), Vec::<String>::new())],
        "the steering queue emptied is announced"
    );

    agent.follow_up(UserMessage::new("follow one"));
    drain(&mut rx);
    assert_eq!(agent.clear_queues(), (Vec::new(), vec!["follow one".to_owned()]));
    assert_eq!(
        queue_updates(&drain(&mut rx)).len(),
        1,
        "the follow-up queue emptied is announced"
    );

    assert_eq!(agent.clear_queues(), (Vec::<String>::new(), Vec::<String>::new()));
    assert!(
        queue_updates(&drain(&mut rx)).is_empty(),
        "nothing queued, nothing announced"
    );
}

/// Whether a request carries the notice text `t`.
fn carries(req: &spidair_types::StreamRequest, t: &str) -> bool {
    req.messages
        .iter()
        .any(|m| serde_json::to_string(m).is_ok_and(|json| json.contains(t)))
}

/// A notice (the engine's cache-bust notice) rides on the next request the agent sends anyway: queued at the end of a
/// run it causes no extra request, and the next prompt's request carries it. A steer here would have made the run
/// ask the model once more (the regression the PTY cache-warning test caught: one request too many).
#[tokio::test]
async fn a_notice_never_causes_a_request_and_rides_on_the_next_one() {
    let mock = Mock::new(vec![Reply::Text("first".into()), Reply::Text("second".into())]);
    let agent = agent(&mock);
    agent.start(UserMessage::new("hi"));
    agent.wait_idle().await;
    agent.notice(UserMessage::new("NOTICE-1"));
    // The agent stays idle: nothing asks the model for the notice alone.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(agent.is_idle());
    assert_eq!(mock.count(), 1, "the notice caused no request");
    agent.start(UserMessage::new("again"));
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2);
    assert!(!carries(&mock.request(0), "NOTICE-1"));
    assert!(
        carries(&mock.request(1), "NOTICE-1"),
        "the next prompt's request carries the notice"
    );
}

/// Queued while a run is active, a notice joins the run's next turn when the run takes one (a tool call), and does not
/// make a run that would end take another turn.
#[tokio::test]
async fn a_notice_during_a_run_joins_its_next_turn_only_when_there_is_one() {
    let mock = Mock::new(vec![calls(vec![call("c1", "echo", json!({"text": "x"}))])]);
    mock.push_fn(|_| Reply::Text("done".into()));
    let agent = agent(&mock);
    agent.notice(UserMessage::new("NOTICE-2"));
    agent.start(UserMessage::new("go"));
    agent.wait_idle().await;
    assert_eq!(mock.count(), 2, "the tool turn and its answer, nothing more");
    assert!(
        carries(&mock.request(0), "NOTICE-2"),
        "a queued notice rides on the run's first request"
    );
    agent.notice(UserMessage::new("NOTICE-3"));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(mock.count(), 2, "a notice after the run ends starts nothing");
}
