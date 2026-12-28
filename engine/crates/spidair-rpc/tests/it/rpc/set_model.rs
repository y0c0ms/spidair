//! `set_model` across providers: the agent's next request goes to the provider the host built for the new model; a
//! model whose provider cannot be built leaves the agent as it was. Two counting providers stand in for the hosts'.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use spidair_agent::{Agent, AgentConfig};
use spidair_rpc::Host;
use spidair_types::{AssistantAccumulator, AssistantEvent, CancelToken, Model, Provider, StopReason, StreamRequest};
use tokio::sync::mpsc;

use super::harness::{Rig, start_with_host};

/// The provider the agent starts with.
const OLD: &str = "alpha";
/// The provider of the model switched to.
const NEW: &str = "beta";
/// A provider the host cannot build (no credentials).
const LOCKED: &str = "gamma";

/// A provider that counts its requests and answers with a text reply naming itself.
struct Counting {
    name: &'static str,
    calls: AtomicUsize,
}

impl Counting {
    fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            calls: AtomicUsize::new(0),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Provider for Counting {
    fn stream(&self, req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel(8);
        let text = format!("reply from {}", self.name);
        tokio::spawn(async move {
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
            let mut acc = AssistantAccumulator::new(&req.model);
            for event in &events {
                acc.apply(event);
                let _ = tx.send(event.clone()).await;
            }
            let done = AssistantEvent::Done {
                reason: StopReason::Stop,
                message: Box::new(acc.into_message()),
            };
            let _ = tx.send(done).await;
        });
        rx
    }
}

/// The host of these tests: `OLD` and `NEW` providers are the counting ones; `LOCKED` cannot be built.
struct TwoProviders {
    catalogue: Vec<Model>,
    providers: BTreeMap<String, Arc<Counting>>,
}

impl Host for TwoProviders {
    fn available_models(&self) -> Vec<Model> {
        self.catalogue.clone()
    }

    fn provider_for(&self, model: &Model) -> Result<Arc<dyn Provider>, String> {
        match self.providers.get(&model.provider) {
            Some(provider) => Ok(provider.clone()),
            None => Err(format!("no credentials for {}", model.provider)),
        }
    }
}

fn model(provider: &str) -> Model {
    Model {
        id: format!("{provider}-model"),
        name: format!("{provider} model"),
        api: "anthropic-messages".into(),
        provider: provider.into(),
        ..Model::default()
    }
}

/// A rig whose agent starts on `OLD`'s model with the `OLD` provider.
fn rig(old: Arc<Counting>, new: Arc<Counting>) -> Rig {
    let catalogue = vec![model(OLD), model(NEW), model(LOCKED)];
    let providers = [(OLD.to_owned(), old.clone()), (NEW.to_owned(), new)]
        .into_iter()
        .collect();
    let host = TwoProviders { catalogue, providers };
    let agent = Agent::new(AgentConfig::new(old, model(OLD)));
    start_with_host(agent, Arc::new(host), None)
}

#[tokio::test]
async fn set_model_to_another_provider_sends_the_next_prompt_there() {
    let old = Counting::new("old");
    let new = Counting::new("new");
    let mut rig = rig(old.clone(), new.clone());

    let reply = rig
        .client
        .call(&format!(
            r#"{{"id":"s","type":"set_model","provider":"{NEW}","modelId":"{NEW}-model"}}"#
        ))
        .await;
    assert_eq!(reply["success"], true, "{reply}");
    assert_eq!(reply["data"]["provider"], NEW);

    let lines = rig
        .client
        .call_until_settled(r#"{"id":"p","type":"prompt","message":"hi"}"#)
        .await;
    assert!(lines.iter().any(|v| v["type"] == "agent_settled"), "{lines:#?}");
    let last = rig.client.call(r#"{"type":"get_last_assistant_text"}"#).await;
    assert_eq!(last["data"]["text"], "reply from new", "{last}");
    assert_eq!(new.calls(), 1, "the new provider gets the request");
    assert_eq!(old.calls(), 0, "the old provider gets no request");
}

#[tokio::test]
async fn set_model_that_cannot_build_its_provider_changes_nothing() {
    let old = Counting::new("old");
    let new = Counting::new("new");
    let mut rig = rig(old.clone(), new.clone());

    let reply = rig
        .client
        .call(&format!(
            r#"{{"id":"s","type":"set_model","provider":"{LOCKED}","modelId":"{LOCKED}-model"}}"#
        ))
        .await;
    assert_eq!(reply["success"], false, "{reply}");
    assert_eq!(reply["error"], format!("no credentials for {LOCKED}"));

    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(
        state["data"]["model"]["id"],
        format!("{OLD}-model"),
        "the model did not change"
    );

    let lines = rig
        .client
        .call_until_settled(r#"{"id":"p","type":"prompt","message":"hi"}"#)
        .await;
    assert!(lines.iter().any(|v| v["type"] == "agent_settled"), "{lines:#?}");
    let last = rig.client.call(r#"{"type":"get_last_assistant_text"}"#).await;
    assert_eq!(last["data"]["text"], "reply from old", "{last}");
    assert_eq!(old.calls(), 1, "the old provider still serves the agent");
    assert_eq!(new.calls(), 0);
}

/// Several providers serve a model under one id, and a provider serves several models: both parts of the name count.
#[tokio::test]
async fn switch_model_takes_the_model_that_has_both_the_provider_and_the_id() {
    let named = |provider: &str, id: &str| Model {
        id: id.into(),
        ..model(provider)
    };
    let (old, new) = (Counting::new("old"), Counting::new("new"));
    let host = TwoProviders {
        catalogue: vec![named(NEW, "large"), named(OLD, "shared"), named(NEW, "shared")],
        providers: [(OLD.to_owned(), old.clone()), (NEW.to_owned(), new)]
            .into_iter()
            .collect(),
    };
    let agent = Agent::new(AgentConfig::new(old, model(OLD)));
    let switched = spidair_rpc::switch_model(&agent, &host, NEW, "shared").expect("switched");
    assert_eq!(switched.full_id(), "beta/shared");
    assert_eq!(agent.config().model.full_id(), "beta/shared");
    let error = spidair_rpc::switch_model(&agent, &host, OLD, "large").unwrap_err();
    assert_eq!(error, "Model not found: alpha/large");
    assert_eq!(
        agent.config().model.full_id(),
        "beta/shared",
        "a refused switch changes nothing"
    );
}
