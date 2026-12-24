//! A model request that waits inside the run: the events of the wait, what the agent says of it meanwhile, and its abort.

use crate::common;

use std::sync::Arc;

use common::{Mock, Reply, model, text};
use spidair_agent::{Agent, AgentConfig};
use spidair_types::{AgentEvent, RequestWait, UserMessage, WaitReason, ids};
use tokio::sync::Notify;

fn wait() -> RequestWait {
    RequestWait {
        reason: WaitReason::UsageLimit,
        attempt: 1,
        since: ids::now_ms(),
        next_try: ids::now_ms() + 900_000,
        until: Some(ids::now_ms() + 7_200_000),
        window: Some("5-hour".into()),
        status: Some(429),
        message: "429 over the limit".into(),
    }
}

#[tokio::test]
async fn a_request_that_waits_and_passes_goes_on_with_the_same_run() {
    let mock = Mock::new(vec![Reply::Waits(vec![wait(), wait()], Box::new(text("answer")))]);
    let agent = Agent::new(AgentConfig::new(mock.clone(), model()));
    let mut events = agent.subscribe();
    agent.prompt(UserMessage::new("go")).await;
    let mut names = Vec::new();
    while let Ok(Some(ev)) = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv()).await {
        match ev {
            AgentEvent::RequestWait { .. } => names.push("wait"),
            AgentEvent::RequestWaitEnd { resumed, .. } => names.push(if resumed { "resumed" } else { "stopped" }),
            AgentEvent::MessageStart { .. } => names.push("message"),
            AgentEvent::AgentEnd { .. } => names.push("end"),
            AgentEvent::AgentSettled { .. } => break,
            _ => {}
        }
    }
    assert_eq!(
        names,
        ["message", "wait", "wait", "resumed", "message", "end"],
        "the user's message, one wait told twice, then the answer of the same run"
    );
    assert_eq!(mock.count(), 1, "the agent sends one request; the provider repeats it");
    assert!(agent.request_wait().is_none());
    assert!(agent.pending_resume().is_none(), "no second wait after the run");
}

#[tokio::test]
async fn an_abort_ends_the_wait_and_the_run() {
    // Nothing comes after the wait: only the abort can end it.
    let never = Reply::Gate(Arc::new(Notify::new()), Box::new(text("never")));
    let mock = Mock::new(vec![Reply::Waits(vec![wait()], Box::new(never))]);
    let agent = Agent::new(AgentConfig::new(mock, model()));
    let mut events = agent.subscribe();
    agent.start(UserMessage::new("go"));
    let mut told = false;
    while let Ok(Some(ev)) = tokio::time::timeout(std::time::Duration::from_secs(5), events.recv()).await {
        match ev {
            AgentEvent::RequestWait { .. } => {
                assert_eq!(agent.request_wait().and_then(|w| w.window).as_deref(), Some("5-hour"));
                agent.abort();
            }
            AgentEvent::RequestWaitEnd { resumed, .. } => {
                assert!(!resumed, "an abort is no answer");
                told = true;
            }
            AgentEvent::AgentSettled { aborted } => {
                assert!(aborted);
                break;
            }
            _ => {}
        }
    }
    assert!(told, "the end of the wait is told");
    assert!(agent.request_wait().is_none());
}
