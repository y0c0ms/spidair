//! Sessions and queues: `new_session`, `set_session_name`, `clear_queue`, `set_auto_retry`, and what `set_model`
//! records in the session (the switch, and the thinking level it clamps to).

use std::sync::Arc;

use serde_json::json;
use spidair_agent::{Agent, AgentConfig};
use spidair_types::ThinkingLevel;

use super::harness::{
    MAPPED, MODEL, NEW_SESSION, PLAIN, PROVIDER, Recording, real_provider, start_model, start_with_host,
};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};

/// A rig on a mock Anthropic server (one text reply), with a [`Recording`] host, on the [`MODEL`] model.
async fn recording_rig(replies: Vec<Reply>) -> (super::harness::Rig, MockAnthropic, Arc<Recording>) {
    let mock = MockAnthropic::start(replies).await;
    let model = start_model(&mock.base_url());
    let agent = Agent::new(AgentConfig::new(real_provider(&model), model));
    let host = Arc::new(Recording::new(&mock.base_url()));
    let rig = start_with_host(agent, host.clone(), None);
    (rig, mock, host)
}

#[tokio::test]
async fn set_model_records_the_switch_and_the_clamped_thinking_level() {
    let (mut rig, _mock, host) = recording_rig(Vec::new()).await;
    rig.client.call(r#"{"type":"set_thinking_level","level":"high"}"#).await;
    let reply = rig
        .client
        .call(&format!(
            r#"{{"id":"m","type":"set_model","provider":"{PROVIDER}","modelId":"{PLAIN}"}}"#
        ))
        .await;
    assert_eq!(reply["success"], true, "{reply}");
    // The plain model has no reasoning: `high` clamps to `off`, and that change is recorded with the switch.
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["thinkingLevel"], "off");
    assert_eq!(
        host.switches.lock().expect("switches").clone(),
        vec![(PROVIDER.to_owned(), PLAIN.to_owned(), Some(ThinkingLevel::Off))]
    );

    // Back to a reasoning model: `off` stays `off`, so no thinking change is recorded.
    rig.client
        .call(&format!(
            r#"{{"id":"m2","type":"set_model","provider":"{PROVIDER}","modelId":"{MODEL}"}}"#
        ))
        .await;
    assert_eq!(
        host.switches.lock().expect("switches").last().expect("second switch").2,
        None
    );
}

#[tokio::test]
async fn set_model_to_a_model_that_keeps_the_level_records_no_thinking_change() {
    let (mut rig, _mock, host) = recording_rig(Vec::new()).await;
    // The mapped model supports `high`, so the level is kept.
    rig.client
        .call(&format!(
            r#"{{"type":"set_model","provider":"{PROVIDER}","modelId":"{MAPPED}"}}"#
        ))
        .await;
    rig.client
        .call(r#"{"type":"set_thinking_level","level":"medium"}"#)
        .await;
    rig.client
        .call(&format!(
            r#"{{"type":"set_model","provider":"{PROVIDER}","modelId":"{MODEL}"}}"#
        ))
        .await;
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["thinkingLevel"], "medium");
    assert_eq!(host.switches.lock().expect("switches").last().expect("switch").2, None);
}

#[tokio::test]
async fn set_thinking_level_records_only_a_change_of_the_clamped_level() {
    let (mut rig, _mock, host) = recording_rig(Vec::new()).await;
    rig.client.call(r#"{"type":"set_thinking_level","level":"high"}"#).await;
    rig.client.call(r#"{"type":"set_thinking_level","level":"high"}"#).await;
    // The switch to the plain model clamps `high` to `off`: that change is recorded with the switch, not as a level.
    rig.client
        .call(&format!(
            r#"{{"type":"set_model","provider":"{PROVIDER}","modelId":"{PLAIN}"}}"#
        ))
        .await;
    // `xhigh` clamps to the level already in place: nothing changes, nothing is recorded.
    rig.client
        .call(r#"{"type":"set_thinking_level","level":"xhigh"}"#)
        .await;
    assert_eq!(*host.levels.lock().expect("levels"), vec![ThinkingLevel::High]);
    assert_eq!(
        host.switches.lock().expect("switches").clone(),
        vec![(PROVIDER.to_owned(), PLAIN.to_owned(), Some(ThinkingLevel::Off))]
    );
}

#[tokio::test]
async fn a_refused_record_keeps_the_model_and_the_level() {
    let mock = MockAnthropic::start(Vec::new()).await;
    let model = start_model(&mock.base_url());
    let agent = Agent::new(AgentConfig::new(real_provider(&model), model));
    let host = Arc::new(Recording::refusing(&mock.base_url()));
    let mut rig = start_with_host(agent, host, None);
    rig.client.call(r#"{"type":"set_thinking_level","level":"high"}"#).await;
    let reply = rig
        .client
        .call(&format!(
            r#"{{"id":"m","type":"set_model","provider":"{PROVIDER}","modelId":"{PLAIN}"}}"#
        ))
        .await;
    assert_eq!(reply["success"], false, "{reply}");
    assert_eq!(reply["error"], "the session refused the switch");
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["model"]["id"], MODEL);
    // The plain model would clamp `high` to `off`: a refused switch leaves the level too.
    assert_eq!(state["data"]["thinkingLevel"], "high");
}

#[tokio::test]
async fn new_session_starts_empty_and_keeps_the_model_and_the_thinking_level() {
    let (mut rig, _mock, _host) = recording_rig(vec![Reply::Text("hello back".into())]).await;
    rig.client.call(r#"{"type":"set_thinking_level","level":"high"}"#).await;
    rig.client
        .call_until_settled(r#"{"type":"prompt","message":"hi"}"#)
        .await;
    let before = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(before["data"]["messageCount"], 2);
    // A name and queued messages (held while idle) belong to the old session.
    rig.client
        .call(r#"{"type":"set_session_name","name":"old work"}"#)
        .await;
    rig.client.call(r#"{"type":"steer","message":"old steer"}"#).await;
    rig.client
        .call(r#"{"type":"follow_up","message":"old follow-up"}"#)
        .await;

    let reply = rig.client.call(r#"{"id":"n","type":"new_session"}"#).await;
    assert_eq!(
        reply,
        json!({"id": "n", "type": "response", "command": "new_session", "success": true, "data": {"cancelled": false}})
    );
    let after = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(after["data"]["messageCount"], 0);
    assert_eq!(after["data"]["sessionId"], NEW_SESSION);
    assert_eq!(after["data"]["model"]["id"], MODEL);
    assert_eq!(after["data"]["thinkingLevel"], "high");
    assert!(
        after["data"]["sessionName"].is_null(),
        "a new session has no name: {after}"
    );
    let queued = rig.client.call(r#"{"type":"clear_queue"}"#).await;
    assert_eq!(queued["data"], json!({"steering": [], "followUp": []}));
    assert_eq!(rig.agent.messages().len(), 0);
    assert_eq!(
        rig.agent.config().session_id.as_deref(),
        Some(NEW_SESSION),
        "requests name the new session"
    );
}

#[tokio::test]
async fn new_session_is_refused_by_a_host_that_keeps_no_sessions() {
    // The harness's plain host keeps no sessions: the default `new_session` says so, and nothing changes.
    let (mut rig, _mock) = super::harness::mock_rig(Vec::new()).await;
    let reply = rig.client.call(r#"{"id":"n","type":"new_session"}"#).await;
    assert_eq!(reply["success"], false, "{reply}");
    assert_eq!(reply["error"], "this host keeps no sessions");
}

#[tokio::test]
async fn set_session_name_trims_refuses_empty_and_shows_in_get_state() {
    let (mut rig, _mock, _host) = recording_rig(Vec::new()).await;
    let empty = rig
        .client
        .call(r#"{"id":"e","type":"set_session_name","name":"   "}"#)
        .await;
    assert_eq!(
        empty,
        json!({"id": "e", "type": "response", "command": "set_session_name", "success": false,
               "error": "Session name cannot be empty"})
    );
    let ok = rig
        .client
        .call(r#"{"id":"s","type":"set_session_name","name":"  Work notes  "}"#)
        .await;
    assert_eq!(
        ok,
        json!({"id": "s", "type": "response", "command": "set_session_name", "success": true})
    );
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["sessionName"], "Work notes");
}

#[tokio::test]
async fn clear_queue_returns_the_queued_texts_and_empties_the_queues() {
    let (mut rig, _mock, _host) = recording_rig(Vec::new()).await;
    // Steering and follow-ups sent to an idle agent are held until the next prompt, so they are still queued.
    rig.client.call(r#"{"type":"steer","message":"first"}"#).await;
    rig.client.call(r#"{"type":"steer","message":"second"}"#).await;
    rig.client.call(r#"{"type":"follow_up","message":"later"}"#).await;
    let cleared = rig.client.call(r#"{"id":"c","type":"clear_queue"}"#).await;
    assert_eq!(
        cleared,
        json!({"id": "c", "type": "response", "command": "clear_queue", "success": true,
               "data": {"steering": ["first", "second"], "followUp": ["later"]}})
    );
    let again = rig.client.call(r#"{"type":"clear_queue"}"#).await;
    assert_eq!(again["data"], json!({"steering": [], "followUp": []}));
}

#[tokio::test]
async fn set_auto_retry_off_succeeds_and_on_still_fails() {
    let (mut rig, _mock, _host) = recording_rig(Vec::new()).await;
    let off = rig
        .client
        .call(r#"{"id":"o","type":"set_auto_retry","enabled":false}"#)
        .await;
    assert_eq!(
        off,
        json!({"id": "o", "type": "response", "command": "set_auto_retry", "success": true})
    );
    let on = rig.client.call(r#"{"type":"set_auto_retry","enabled":true}"#).await;
    assert_eq!(on["success"], false);
    assert!(
        on["error"].as_str().is_some_and(|e| e.contains("automatic retry")),
        "{on}"
    );
}

/// A level change the session cannot record is refused, and the level stays.
#[tokio::test]
async fn a_refused_record_leaves_the_thinking_level_as_it_was() {
    let (mut rig, _mock, host) = recording_rig(Vec::new()).await;
    rig.client.call(r#"{"type":"set_thinking_level","level":"high"}"#).await;
    host.refuse_level.store(true, std::sync::atomic::Ordering::SeqCst);
    let level = rig.client.call(r#"{"type":"set_thinking_level","level":"low"}"#).await;
    assert_eq!(level["error"], "the session refused the level", "{level}");
    let state = rig.client.call(r#"{"type":"get_state"}"#).await;
    assert_eq!(state["data"]["thinkingLevel"], "high");
}

/// The level written to the session is the user's choice as it is now, also where the model before sent another one: the
/// switch to a model that has no such level clamps it, and choosing the level that is sent makes it the choice.
#[tokio::test]
async fn a_level_that_differs_from_the_recorded_choice_is_recorded() {
    let (mut rig, _mock, host) = recording_rig(Vec::new()).await;
    rig.client.call(r#"{"type":"set_thinking_level","level":"low"}"#).await;
    // The mapped model lacks `low`: it sends another level, and the choice stays `low` (a host switch, as the panel does).
    spidair_rpc::switch_model(&rig.agent, host.as_ref(), PROVIDER, MAPPED).expect("switched");
    let sent = rig.agent.config().thinking;
    assert_ne!(sent, ThinkingLevel::Low);
    rig.client
        .call(&format!(
            r#"{{"type":"set_thinking_level","level":"{}"}}"#,
            sent.as_str()
        ))
        .await;
    assert_eq!(*host.levels.lock().expect("levels"), vec![ThinkingLevel::Low, sent]);

    // The same through `set_model`, which makes the level sent the choice.
    let (mut rig, _mock, host) = recording_rig(Vec::new()).await;
    rig.client.call(r#"{"type":"set_thinking_level","level":"low"}"#).await;
    spidair_rpc::switch_model(&rig.agent, host.as_ref(), PROVIDER, MAPPED).expect("switched");
    let sent = rig.agent.config().thinking;
    rig.client
        .call(&format!(
            r#"{{"type":"set_model","provider":"{PROVIDER}","modelId":"{MAPPED}"}}"#
        ))
        .await;
    assert_eq!(
        host.switches.lock().expect("switches").last().expect("switch").2,
        Some(sent)
    );
}

/// `new_session` on a session that is busy, named and has a message waiting: all three go.
#[tokio::test]
async fn new_session_ends_the_run_and_drops_the_name_and_the_queue() {
    let mock = MockAnthropic::start(Vec::new()).await;
    let model = start_model(&mock.base_url());
    let agent = Agent::new(AgentConfig::new(Arc::new(super::harness::Hang), model));
    let mut rig = start_with_host(agent, Arc::new(Recording::new(&mock.base_url())), None);
    rig.client.call(r#"{"type":"set_session_name","name":"old one"}"#).await;
    rig.client.send(r#"{"id":"p1","type":"prompt","message":"long"}"#).await;
    rig.client.read_until(|v| v["id"] == "p1").await;
    rig.client.send(r#"{"id":"q1","type":"steer","message":"later"}"#).await;
    rig.client.read_until(|v| v["id"] == "q1").await;
    let named = rig.client.call(r#"{"id":"g","type":"get_state"}"#).await;
    assert_eq!(named["data"]["sessionName"], "old one");

    rig.client.send(r#"{"id":"n","type":"new_session"}"#).await;
    let lines = rig.client.read_until(|v| v["id"] == "n").await;
    assert!(
        lines.contains(&json!({"type": "agent_settled", "aborted": true})),
        "the run ended as aborted before the answer: {lines:#?}"
    );
    let after = rig.client.call(r#"{"id":"g2","type":"get_state"}"#).await;
    assert!(after["data"]["sessionName"].is_null(), "{after}");
    let queued = rig.client.call(r#"{"id":"c","type":"clear_queue"}"#).await;
    assert_eq!(queued["data"], json!({"steering": [], "followUp": []}));
}
