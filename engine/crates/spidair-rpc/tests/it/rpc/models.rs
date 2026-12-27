//! Models and thinking levels: `set_model`, `get_available_models`, `set_thinking_level`,
//! `get_available_thinking_levels`, `cycle_thinking_level`.

use std::sync::Arc;

use serde_json::json;

use spidair_agent::{Agent, AgentConfig};
use spidair_rpc::Host;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use spidair_types::{BoxFuture, Model, Provider, ThinkingLevel, UserMessage};

use super::harness::{
    MAPPED, NO_CREDENTIALS, OTHER_PROVIDER, PLAIN, PROVIDER, catalogue, mock_rig, real_provider, start, start_model,
    start_with_host,
};

#[tokio::test]
async fn set_model_switches_to_a_model_of_the_same_provider() {
    let (mut rig, mock) = mock_rig(Vec::new()).await;
    let catalogue = catalogue(&mock.base_url());
    let plain = catalogue.iter().find(|m| m.id == PLAIN).expect("plain model");
    let reply = rig
        .client
        .call(&format!(
            r#"{{"id":"m","type":"set_model","provider":"{PROVIDER}","modelId":"{PLAIN}"}}"#
        ))
        .await;
    assert_eq!(
        reply,
        json!({"id": "m", "type": "response", "command": "set_model", "success": true,
               "data": serde_json::to_value(plain).expect("model json")})
    );
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["model"]["id"], PLAIN);
}

#[tokio::test]
async fn set_model_refuses_an_unknown_model() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    assert_eq!(
        rig.client
            .call(r#"{"id":"m","type":"set_model","provider":"nope","modelId":"x"}"#)
            .await,
        json!({"id": "m", "type": "response", "command": "set_model", "success": false,
               "error": "Model not found: nope/x"})
    );
}

#[tokio::test]
async fn set_model_reports_why_a_provider_cannot_be_built() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    let reply = rig
        .client
        .call(&format!(
            r#"{{"id":"m","type":"set_model","provider":"openai","modelId":"{NO_CREDENTIALS}"}}"#
        ))
        .await;
    assert_eq!(
        reply,
        json!({"id": "m", "type": "response", "command": "set_model", "success": false,
               "error": "no credentials for openai"})
    );
}

#[tokio::test]
async fn set_model_switches_to_a_model_of_another_provider() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    let reply = rig
        .client
        .call(&format!(
            r#"{{"id":"m","type":"set_model","provider":"{OTHER_PROVIDER}","modelId":"{OTHER_PROVIDER}"}}"#
        ))
        .await;
    assert_eq!(reply["success"], true, "{reply}");
    assert_eq!(reply["data"]["provider"], OTHER_PROVIDER);
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["model"]["id"], OTHER_PROVIDER);
}

#[tokio::test]
async fn get_available_models_lists_the_host_catalogue() {
    let (mut rig, mock) = mock_rig(Vec::new()).await;
    let reply = rig.client.call(r#"{"id":"a","type":"get_available_models"}"#).await;
    assert_eq!(reply["success"], true);
    assert_eq!(
        reply["data"],
        json!({"models": serde_json::to_value(catalogue(&mock.base_url())).expect("catalogue json")})
    );
}

#[tokio::test]
async fn set_thinking_level_shows_in_get_state() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    assert_eq!(
        rig.client
            .call(r#"{"id":"t","type":"set_thinking_level","level":"high"}"#)
            .await,
        json!({"id": "t", "type": "response", "command": "set_thinking_level", "success": true})
    );
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["thinkingLevel"], "high");
}

#[tokio::test]
async fn set_thinking_level_is_refused_once_a_request_has_fixed_the_effort() {
    let (mut rig, _mock) = mock_rig(vec![Reply::Text("hello".into())]).await;
    rig.client
        .call(r#"{"type":"set_thinking_level","level":"medium"}"#)
        .await;
    rig.client
        .call_until_settled(r#"{"id":"p1","type":"prompt","message":"say hi"}"#)
        .await;
    let reply = rig
        .client
        .call(r#"{"id":"t","type":"set_thinking_level","level":"high"}"#)
        .await;
    assert_eq!(reply["success"], false, "{reply}");
    assert!(
        reply["error"]
            .as_str()
            .is_some_and(|e| e.contains("cannot change the thinking level mid-session")),
        "{reply}"
    );
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(
        state["data"]["thinkingLevel"], "medium",
        "a refused change changes nothing"
    );
}

/// A host whose session takes its time to record a level: with `prompts`, a whole prompt runs meanwhile. `fails`: then it
/// cannot record it.
struct SlowRecord {
    agent: Agent,
    prompts: bool,
    fails: bool,
}

impl Host for SlowRecord {
    fn available_models(&self) -> Vec<Model> {
        Vec::new()
    }

    fn provider_for(&self, _model: &Model) -> Result<Arc<dyn Provider>, String> {
        Err("not asked here".into())
    }

    fn record_thinking(&self, _level: ThinkingLevel) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async {
            if self.prompts {
                self.agent.start(UserMessage::new("sent just before"));
                wait_for_a_request(&self.agent).await;
            }
            if self.fails {
                Err("the disk is full".into())
            } else {
                Ok(())
            }
        })
    }
}

/// Long enough for a run that just started to reach its request, which must not go out while the level is being saved.
async fn wait_for_a_request(agent: &Agent) {
    for _ in 0..50 {
        if agent.request_thinking().is_some() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// The answer to `set_thinking_level high` with a [`SlowRecord`] host, the level in force and the effort of the session's
/// requests afterwards.
async fn high_on_a_slow_record(
    prompts: bool,
    fails: bool,
) -> (serde_json::Value, ThinkingLevel, Option<ThinkingLevel>) {
    let mock = MockAnthropic::start(vec![Reply::Text("hello".into())]).await;
    let model = start_model(&mock.base_url());
    let agent = Agent::new(AgentConfig::new(real_provider(&model), model));
    agent.set_thinking(ThinkingLevel::Medium);
    let host = SlowRecord {
        agent: agent.clone(),
        prompts,
        fails,
    };
    let mut rig = start_with_host(agent.clone(), Arc::new(host), None);
    rig.client
        .send(r#"{"id":"t","type":"set_thinking_level","level":"high"}"#)
        .await;
    let lines = rig.client.read_until(|v| v["command"] == "set_thinking_level").await;
    let reply = lines.last().cloned().unwrap_or_default();
    agent.wait_idle().await;
    (reply, agent.config().thinking, agent.request_thinking())
}

#[tokio::test]
async fn a_level_set_while_a_prompt_starts_is_the_level_its_request_sends() {
    let (reply, level, sent) = high_on_a_slow_record(true, false).await;
    assert_eq!(reply["success"], true, "{reply}");
    assert_eq!((level, sent), (ThinkingLevel::High, Some(ThinkingLevel::High)));
}

#[tokio::test]
async fn a_level_that_cannot_be_recorded_is_not_sent_and_the_old_one_is_back() {
    let (reply, level, sent) = high_on_a_slow_record(true, true).await;
    assert_eq!(reply["success"], false, "{reply}");
    assert_eq!(reply["error"], "the disk is full", "{reply}");
    // The prompt's request waited for the record: it went out at the old level.
    assert_eq!((level, sent), (ThinkingLevel::Medium, Some(ThinkingLevel::Medium)));
}

#[tokio::test]
async fn a_level_that_cannot_be_recorded_is_taken_back() {
    let (reply, level, sent) = high_on_a_slow_record(false, true).await;
    assert_eq!(
        (&reply["success"], &reply["error"]),
        (&json!(false), &json!("the disk is full"))
    );
    assert_eq!((level, sent), (ThinkingLevel::Medium, None));
}

#[tokio::test]
async fn set_thinking_level_is_clamped_to_the_model() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    rig.client
        .call(&format!(
            r#"{{"type":"set_model","provider":"{PROVIDER}","modelId":"{PLAIN}"}}"#
        ))
        .await;
    rig.client.call(r#"{"type":"set_thinking_level","level":"high"}"#).await;
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(
        state["data"]["thinkingLevel"], "off",
        "a non-reasoning model is always off"
    );
}

#[tokio::test]
async fn available_thinking_levels_follow_the_model() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    let levels = |v: &serde_json::Value| v["data"]["levels"].clone();
    let reasoning = rig.client.call(r#"{"type":"get_available_thinking_levels"}"#).await;
    assert_eq!(levels(&reasoning), json!(["off", "minimal", "low", "medium", "high"]));

    rig.client
        .call(&format!(
            r#"{{"type":"set_model","provider":"{PROVIDER}","modelId":"{PLAIN}"}}"#
        ))
        .await;
    let plain = rig.client.call(r#"{"type":"get_available_thinking_levels"}"#).await;
    assert_eq!(levels(&plain), json!(["off"]));

    rig.client
        .call(&format!(
            r#"{{"type":"set_model","provider":"{PROVIDER}","modelId":"{MAPPED}"}}"#
        ))
        .await;
    let mapped = rig
        .client
        .call(r#"{"id":"l","type":"get_available_thinking_levels"}"#)
        .await;
    assert_eq!(
        mapped,
        json!({"id": "l", "type": "response", "command": "get_available_thinking_levels", "success": true,
               "data": {"levels": ["off", "minimal", "medium", "high", "xhigh"]}})
    );
}

#[tokio::test]
async fn cycle_thinking_level_steps_and_wraps() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    for expected in ["minimal", "low", "medium", "high", "off"] {
        let reply = rig.client.call(r#"{"type":"cycle_thinking_level"}"#).await;
        assert_eq!(reply["data"], json!({"level": expected}));
    }
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["thinkingLevel"], "off");
}

#[tokio::test]
async fn cycle_thinking_level_is_null_when_there_is_no_choice() {
    let (mut rig, _mock) = mock_rig(Vec::new()).await;
    rig.client
        .call(&format!(
            r#"{{"type":"set_model","provider":"{PROVIDER}","modelId":"{PLAIN}"}}"#
        ))
        .await;
    let reply = rig.client.call(r#"{"id":"c","type":"cycle_thinking_level"}"#).await;
    assert_eq!(
        reply,
        json!({"id": "c", "type": "response", "command": "cycle_thinking_level", "success": true, "data": null})
    );
}

/// The operator's rule (#53): where turning thinking on or off changes the request, rpc refuses it mid-session, and the
/// level stays.
#[tokio::test]
async fn thinking_cannot_be_turned_off_or_on_after_a_request_over_rpc() {
    for (first, then, word) in [("off", "high", "turned on"), ("medium", "off", "turned off")] {
        let mock = MockAnthropic::start(vec![Reply::Text("hello".into())]).await;
        let mut model = start_model(&mock.base_url());
        model.compat = Some(json!({"supportsMidConvoEffort": true}));
        let agent = Agent::new(AgentConfig::new(real_provider(&model), model));
        let mut rig = start(agent, &mock.base_url(), None);
        rig.client
            .call(&format!(r#"{{"type":"set_thinking_level","level":"{first}"}}"#))
            .await;
        rig.client
            .call_until_settled(r#"{"id":"p1","type":"prompt","message":"say hi"}"#)
            .await;
        let reply = rig
            .client
            .call(&format!(r#"{{"id":"t","type":"set_thinking_level","level":"{then}"}}"#))
            .await;
        assert_eq!(reply["success"], false, "{reply}");
        assert!(reply["error"].as_str().is_some_and(|e| e.contains(word)), "{reply}");
        let state = rig.client.call(r#"{"type":"get_state"}"#).await;
        assert_eq!(state["data"]["thinkingLevel"], first);
    }
}
