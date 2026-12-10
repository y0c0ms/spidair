//! The run's decision waits for the effects subscriber to handle the turn's events: a steer that it sends at `turn_end`
//! (as an extension does, through the event relay) joins the next request. It cannot hold the run for longer than the
//! bound, and a plain subscriber never holds the run.

use std::time::{Duration, Instant};

use crate::common::{Mock, agent, call, calls, text};
use serde_json::json;
use spidair_agent::{Agent, AgentEvents};
use spidair_types::{AgentEvent, Message, UserMessage};

/// A subscriber that plays a slow extension: it steers once, 200 ms after the first turn end that matches `final_turn`
/// (the last response of the run, or a turn that called a tool).
async fn slow_extension(mut events: AgentEvents, agent: Agent, final_turn: bool) {
    while let Some(event) = events.recv().await {
        if is_final_turn_end(&event) == final_turn {
            tokio::time::sleep(Duration::from_millis(200)).await;
            agent.steer(UserMessage::new("steer me"));
            return;
        }
    }
}

/// The end of a turn that has no tool calls: the one that ends the run.
fn is_final_turn_end(event: &AgentEvent) -> bool {
    matches!(event, AgentEvent::TurnEnd { tool_results, .. } if tool_results.is_empty())
}

/// The text of every user message in request `i`.
fn user_texts(mock: &Mock, i: usize) -> Vec<String> {
    mock.request(i)
        .messages
        .iter()
        .filter_map(|m| match m {
            Message::User(u) => Some(u.content.text()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_steer_sent_at_a_tool_turn_end_joins_the_next_request() {
    // The first turn calls a tool; its turn end steers 200 ms after the event reached the subscriber. The steer must be
    // in the request that follows the tool batch: no further request is made for it.
    let mock = Mock::new(vec![calls(vec![call("c1", "echo", json!({"x": 1}))]), text("done")]);
    let agent: Agent = agent(&mock);
    let events = agent.subscribe_effects();
    tokio::spawn(slow_extension(events, agent.clone(), false));
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(mock.count(), 2, "the steer joins the request after the tool batch");
    assert!(
        user_texts(&mock, 1).iter().any(|t| t == "steer me"),
        "the second request carries the steer: {:?}",
        user_texts(&mock, 1)
    );
    assert!(
        agent.clear_queues().0.is_empty(),
        "nothing is left queued after the run"
    );
}

#[tokio::test]
async fn a_steer_sent_at_the_final_turn_end_joins_a_request_before_the_run_ends() {
    // The model's last answer ends the run only once the steer is queued: the steer starts one more request.
    let mock = Mock::new(vec![calls(vec![call("c1", "echo", json!({"x": 1}))]), text("done")]);
    let agent: Agent = agent(&mock);
    let events = agent.subscribe_effects();
    tokio::spawn(slow_extension(events, agent.clone(), true));
    agent.prompt(UserMessage::new("go")).await;
    assert_eq!(mock.count(), 3, "the final answer's steer makes one more request");
    assert!(
        user_texts(&mock, 2).iter().any(|t| t == "steer me"),
        "the third request carries the steer: {:?}",
        user_texts(&mock, 2)
    );
}

#[tokio::test]
async fn a_subscriber_that_never_pulls_does_not_hold_the_run_for_long() {
    let mock = Mock::new(vec![text("done")]);
    let agent: Agent = agent(&mock);
    // Held and never polled: the run must not wait for it beyond the bound.
    let _stuck = agent.subscribe_effects();
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(10), agent.prompt(UserMessage::new("go")))
        .await
        .expect("the run ended");
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(2), "the bound is waited out: {waited:?}");
    assert!(waited < Duration::from_secs(5), "and no longer: {waited:?}");
    assert_eq!(mock.count(), 1);
}

#[tokio::test]
async fn a_plain_subscriber_that_never_pulls_does_not_hold_the_run() {
    let mock = Mock::new(vec![text("done")]);
    let agent = agent(&mock);
    let _observer = agent.subscribe();
    let started = Instant::now();
    agent.prompt(UserMessage::new("go")).await;
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
}
