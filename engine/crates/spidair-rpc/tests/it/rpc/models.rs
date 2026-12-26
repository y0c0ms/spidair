//! Models and thinking levels: `set_model`, `get_available_models`, `set_thinking_level`,
//! `get_available_thinking_levels`, `cycle_thinking_level`.

use serde_json::json;

use spidair_testkit::mock_anthropic::Reply;

use super::harness::{MAPPED, NO_CREDENTIALS, OTHER_PROVIDER, PLAIN, PROVIDER, catalogue, mock_rig};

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
