//! The provider and the model are switched together (`set_selection`), and the queues can be cleared with their texts
//! (`clear_queues`). Providers here answer with their own name, so a request shows which pair it went with.

use std::sync::Arc;
use std::thread;

use spidair_agent::{Agent, AgentConfig};
use spidair_types::{
    AssistantAccumulator, AssistantEvent, CancelToken, Message, Model, Provider, StopReason, StreamRequest,
    ThinkingLevel, UserMessage,
};
use tokio::sync::mpsc;

/// A provider that answers with its name and the model id it was asked for.
struct Named(&'static str);

impl Provider for Named {
    fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let (tx, rx) = mpsc::channel(8);
        let text = format!("{} {}", self.0, req.model.id);
        tokio::spawn(async move {
            let mut acc = AssistantAccumulator::new(&req.model);
            let events = [
                AssistantEvent::Start,
                AssistantEvent::TextStart { content_index: 0 },
                AssistantEvent::TextDelta {
                    content_index: 0,
                    delta: text,
                },
                AssistantEvent::TextEnd {
                    content_index: 0,
                    text_signature: None,
                },
            ];
            for event in &events {
                acc.apply(event);
                let _ = tx.send(event.clone()).await;
            }
            let _ = tx
                .send(AssistantEvent::Done {
                    reason: StopReason::Stop,
                    message: Box::new(acc.into_message()),
                })
                .await;
        });
        rx
    }
}

fn model(id: &str) -> Model {
    Model {
        id: id.into(),
        ..Model::default()
    }
}

/// The reply text of the last assistant message.
fn last_text(agent: &Agent) -> String {
    match agent.messages().last() {
        Some(Message::Assistant(a)) => a.text(),
        other => panic!("no assistant reply: {other:?}"),
    }
}

#[test]
fn a_change_of_model_clears_the_fixed_request_effort_and_the_same_pair_keeps_it() {
    let agent = Agent::new(AgentConfig::new(Arc::new(Named("old")), model("m1")));
    agent.set_request_thinking(Some(ThinkingLevel::High));
    agent.set_selection(Arc::new(Named("old")), model("m1"));
    assert_eq!(
        agent.request_thinking(),
        Some(ThinkingLevel::High),
        "the same provider and model keep it"
    );
    agent.set_selection(Arc::new(Named("new")), model("m2"));
    assert_eq!(agent.request_thinking(), None, "another model fixes its own effort");
}

#[tokio::test]
async fn set_selection_sends_the_next_request_to_the_new_pair() {
    let old: Arc<dyn Provider> = Arc::new(Named("old"));
    let agent = Agent::new(AgentConfig::new(old, model("m1")));
    agent.prompt(UserMessage::new("one")).await;
    assert_eq!(last_text(&agent), "old m1");

    agent.set_selection(Arc::new(Named("new")), model("m2"));
    let cfg = agent.config();
    assert_eq!(cfg.model.id, "m2");
    agent.prompt(UserMessage::new("two")).await;
    assert_eq!(last_text(&agent), "new m2", "both halves of the pair changed");
}

#[test]
fn a_reader_never_sees_a_provider_and_a_model_from_different_pairs() {
    let (a, b): (Arc<dyn Provider>, Arc<dyn Provider>) = (Arc::new(Named("a")), Arc::new(Named("b")));
    let agent = Agent::new(AgentConfig::new(a.clone(), model("ma")));
    let writer = {
        let agent = agent.clone();
        let pairs = [(a.clone(), model("ma")), (b.clone(), model("mb"))];
        thread::spawn(move || {
            for i in 0..20_000 {
                let (provider, model) = &pairs[i % 2];
                agent.set_selection(provider.clone(), model.clone());
            }
        })
    };
    // Every snapshot is one whole pair: the provider named `a` with `ma`, or `b` with `mb`.
    for _ in 0..20_000 {
        let cfg = agent.config();
        let is_a = Arc::ptr_eq(&cfg.provider, &a);
        let pair_ok = (is_a && cfg.model.id == "ma") || (!is_a && cfg.model.id == "mb");
        assert!(pair_ok, "mixed pair: model {} with the other provider", cfg.model.id);
    }
    writer.join().expect("writer");
}

#[tokio::test]
async fn clear_queues_returns_the_texts_in_order_and_empties_both_queues() {
    let agent = Agent::new(AgentConfig::new(Arc::new(Named("x")), model("m")));
    // Idle agent: queued messages are held, not run.
    agent.steer(UserMessage::new("s1"));
    agent.steer(UserMessage::new("s2"));
    agent.follow_up(UserMessage::new("f1"));
    assert_eq!(
        agent.clear_queues(),
        (vec!["s1".to_owned(), "s2".to_owned()], vec!["f1".to_owned()])
    );
    assert_eq!(agent.clear_queues(), (Vec::new(), Vec::new()));
    assert!(agent.messages().is_empty(), "nothing was run");
}
