//! `ask_user_question` over RPC: the questions go out as `extension_ui_request` lines, the answers come back as
//! `extension_ui_response` lines and reach the model as the tool result. Unknown and late answers write nothing, and
//! the command loop serves other commands while a question waits.

use std::sync::Arc;

use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::sync::mpsc;

use super::harness::{Rig, real_provider, response, start_asking, start_model};

/// The text a model reads for an answered question (rpiv's envelope, `format_answers`).
const ANSWERED: &str = "User has answered your questions:";
/// The text a model reads when the user abandoned the questionnaire.
const DECLINED: &str = "User declined to answer questions";

fn option(label: &str, description: &str) -> Value {
    json!({"label": label, "description": description})
}

/// A one-question questionnaire: header "Pick", options Alpha, Beta, Gamma.
fn one_question() -> Value {
    json!({"questions": [{
        "question": "Which?",
        "header": "Pick",
        "options": [option("Alpha", "a"), option("Beta", "b"), option("Gamma", "c")],
    }]})
}

/// A rig whose session has the `ask_user_question` tool. The model asks `args` on its first request and answers
/// "thanks" to the tool result.
async fn asking_rig(args: Value) -> (Rig, MockAnthropic) {
    let mock = MockAnthropic::start(vec![Reply::ToolUse {
        id: "toolu_ask".into(),
        name: "ask_user_question".into(),
        input: args,
        then_text: "thanks".into(),
    }])
    .await;
    let model = start_model(&mock.base_url());
    let (ask_tx, ask_rx) = mpsc::unbounded_channel();
    let mut cfg = AgentConfig::new(real_provider(&model), model);
    cfg.tools = vec![Arc::new(spidair_ask::tool(ask_tx))];
    let rig = start_asking(Agent::new(cfg), &mock.base_url(), None, ask_rx);
    (rig, mock)
}

/// Starts the questionnaire of `asking_rig` and returns the first `extension_ui_request` line.
async fn start_run(rig: &mut Rig) -> Value {
    rig.client
        .send(r#"{"id":"p1","type":"prompt","message":"ask me"}"#)
        .await;
    dialog(rig).await
}

/// The next `extension_ui_request` line; the lines before it (run events) are not checked here.
async fn dialog(rig: &mut Rig) -> Value {
    rig.client
        .read_until(|v| v["type"] == "extension_ui_request")
        .await
        .pop()
        .expect("a dialog line")
}

fn answer(id: &str, body: Value) -> String {
    let mut line = json!({"type": "extension_ui_response", "id": id});
    if let (Some(line), Value::Object(body)) = (line.as_object_mut(), body) {
        line.extend(body);
    }
    line.to_string()
}

/// True when some string inside `v` contains `needle`.
fn mentions(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s.contains(needle),
        Value::Array(items) => items.iter().any(|x| mentions(x, needle)),
        Value::Object(map) => map.values().any(|x| mentions(x, needle)),
        _ => false,
    }
}

/// The tool result text the model got in its second request.
fn model_read(mock: &MockAnthropic) -> Value {
    let requests = mock.requests();
    assert_eq!(requests.len(), 2, "one request for the tool call, one after it");
    requests[1].clone()
}

#[tokio::test]
async fn a_question_is_written_as_a_select_dialog() {
    let (mut rig, _mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    assert_eq!(line["type"], "extension_ui_request");
    assert!(line["id"].as_str().is_some_and(|id| !id.is_empty()), "{line}");
    let mut expected = line.clone();
    expected["id"] = json!("<fresh>");
    assert_eq!(
        expected,
        json!({
            "type": "extension_ui_request",
            "id": "<fresh>",
            "method": "select",
            "title": "[Pick] Which?",
            "options": ["1. Alpha — a", "2. Beta — b", "3. Gamma — c", "4. Type something."],
        })
    );
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&id, json!({"cancelled": true}))).await;
    rig.client.until_settled().await;
}

#[tokio::test]
async fn a_chosen_option_reaches_the_model_as_the_answer() {
    let (mut rig, mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    let id = line["id"].as_str().unwrap().to_owned();
    // The host sends back the line it showed (rpiv: an offered line picks that option).
    rig.client.send(&answer(&id, json!({"value": "2. Beta — b"}))).await;
    let lines = rig.client.until_settled().await;
    assert_eq!(lines.last(), Some(&json!({"type": "agent_settled", "aborted": false})));
    assert!(mentions(
        &model_read(&mock),
        &format!("{ANSWERED} \"Which?\"=\"Beta\". ")
    ));
    assert_eq!(mock.exhausted(), 0);
}

#[tokio::test]
async fn a_bare_number_or_a_label_picks_an_option() {
    for (reply, picked) in [("3", "Gamma"), ("Beta", "Beta")] {
        let (mut rig, mock) = asking_rig(one_question()).await;
        let line = start_run(&mut rig).await;
        let id = line["id"].as_str().unwrap().to_owned();
        rig.client.send(&answer(&id, json!({"value": reply}))).await;
        rig.client.until_settled().await;
        assert!(
            mentions(&model_read(&mock), &format!("\"Which?\"=\"{picked}\"")),
            "{reply}"
        );
    }
}

#[tokio::test]
async fn a_typed_reply_is_the_answer_verbatim() {
    let (mut rig, mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&id, json!({"value": "none of these"}))).await;
    rig.client.until_settled().await;
    assert!(mentions(&model_read(&mock), "\"Which?\"=\"none of these\""));
}

#[tokio::test]
async fn the_type_something_row_opens_an_input_and_its_text_is_the_answer() {
    let (mut rig, mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client
        .send(&answer(&id, json!({"value": "4. Type something."})))
        .await;
    let input = dialog(&mut rig).await;
    assert_eq!(
        json!({"type": input["type"], "method": input["method"], "placeholder": input["placeholder"],
               "title": input["title"]}),
        json!({
            "type": "extension_ui_request",
            "method": "input",
            "placeholder": "",
            "title": "[Pick] Which?\n\n1. Alpha — a\n2. Beta — b\n3. Gamma — c\n\nType your answer:",
        })
    );
    let input_id = input["id"].as_str().unwrap().to_owned();
    rig.client
        .send(&answer(&input_id, json!({"value": "my own words"})))
        .await;
    rig.client.until_settled().await;
    assert!(mentions(&model_read(&mock), "\"Which?\"=\"my own words\""));
}

#[tokio::test]
async fn cancelling_the_typed_input_goes_back_to_the_options() {
    let (mut rig, mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client
        .send(&answer(&id, json!({"value": "4. Type something."})))
        .await;
    let input = dialog(&mut rig).await;
    let input_id = input["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&input_id, json!({"cancelled": true}))).await;
    let again = dialog(&mut rig).await;
    assert_eq!(again["method"], "select", "back to the options");
    let again_id = again["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&again_id, json!({"value": "1"}))).await;
    rig.client.until_settled().await;
    assert!(mentions(&model_read(&mock), "\"Which?\"=\"Alpha\""));
}

#[tokio::test]
async fn cancelling_the_question_declines_the_whole_questionnaire() {
    let args = json!({"questions": [
        {"question": "First?", "header": "One", "options": [option("A", "a"), option("B", "b")]},
        {"question": "Second?", "header": "Two", "options": [option("C", "c"), option("D", "d")]},
    ]});
    let (mut rig, mock) = asking_rig(args).await;
    let line = start_run(&mut rig).await;
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&id, json!({"cancelled": true}))).await;
    let lines = rig
        .client
        .read_until(|v| v["type"] == "agent_settled" || v["type"] == "extension_ui_request")
        .await;
    assert!(
        lines.iter().all(|v| v["type"] != "extension_ui_request"),
        "the second question is not asked after a cancel"
    );
    assert!(mentions(&model_read(&mock), DECLINED));
}

#[tokio::test]
async fn each_question_of_a_questionnaire_is_its_own_dialog_with_its_own_id() {
    let args = json!({"questions": [
        {"question": "First?", "header": "One", "options": [option("A", "a"), option("B", "b")]},
        {"question": "Second?", "header": "Two", "options": [option("C", "c"), option("D", "d")]},
    ]});
    let (mut rig, mock) = asking_rig(args).await;
    let first = start_run(&mut rig).await;
    assert_eq!(first["title"], "[One] First?");
    let first_id = first["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&first_id, json!({"value": "2"}))).await;
    let second = dialog(&mut rig).await;
    assert_eq!(second["title"], "[Two] Second?");
    assert_ne!(second["id"], first["id"], "a fresh id per request");
    let second_id = second["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&second_id, json!({"value": "1"}))).await;
    rig.client.until_settled().await;
    let read = model_read(&mock);
    assert!(mentions(&read, "\"First?\"=\"B\". \"Second?\"=\"C\"."), "{read}");
}

#[tokio::test]
async fn a_multi_select_reads_numbers_and_custom_text() {
    let args = json!({"questions": [{
        "question": "Which parts?",
        "header": "Parts",
        "multiSelect": true,
        "options": [option("Alpha", "a"), option("Beta", "b"), option("Gamma", "c")],
    }]});
    let (mut rig, mock) = asking_rig(args).await;
    let input = start_run(&mut rig).await;
    assert_eq!(input["method"], "input");
    assert_eq!(input["placeholder"], "1,3; custom answer");
    assert!(
        input["title"]
            .as_str()
            .is_some_and(|t| t.starts_with("[Parts] Which parts?\n\n1. Alpha — a\n2. Beta — b\n3. Gamma — c\n\n")),
        "{input}"
    );
    let id = input["id"].as_str().unwrap().to_owned();
    rig.client
        .send(&answer(&id, json!({"value": "3,1,1; extra text"})))
        .await;
    rig.client.until_settled().await;
    assert!(mentions(
        &model_read(&mock),
        "\"Which parts?\"=\"Gamma, Alpha, extra text\""
    ));
}

#[tokio::test]
async fn a_preview_is_folded_into_the_title_and_kept_for_the_model() {
    let args = json!({"questions": [{
        "question": "Layout?",
        "header": "Look",
        "options": [
            {"label": "Wide", "description": "w", "preview": "| wide |"},
            option("Narrow", "n"),
        ],
    }]});
    let (mut rig, mock) = asking_rig(args).await;
    let line = start_run(&mut rig).await;
    assert_eq!(line["title"], "[Look] Layout?\n\n--- 1. Wide preview ---\n| wide |");
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&id, json!({"value": "1"}))).await;
    rig.client.until_settled().await;
    assert!(mentions(
        &model_read(&mock),
        "\"Layout?\"=\"Wide\". selected preview: | wide |."
    ));
}

#[tokio::test]
async fn commands_are_served_while_a_question_waits() {
    let (mut rig, mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    let id = line["id"].as_str().unwrap().to_owned();
    // The dialog is open: the command loop still answers, and a response to the dialog then completes the run.
    let state = rig.client.call(r#"{"id":"s1","type":"get_state"}"#).await;
    assert_eq!(response(std::slice::from_ref(&state), "s1")["success"], true);
    assert_eq!(state["data"]["isStreaming"], true, "the run waits for the answer");
    rig.client.send(&answer(&id, json!({"value": "1"}))).await;
    rig.client.until_settled().await;
    assert!(mentions(&model_read(&mock), "\"Which?\"=\"Alpha\""));
}

#[tokio::test]
async fn abort_ends_the_question_and_a_late_answer_writes_nothing() {
    let (mut rig, mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client.send(r#"{"id":"a1","type":"abort"}"#).await;
    let mut lines = Vec::new();
    while !(lines.iter().any(|v: &Value| v["type"] == "agent_settled")
        && lines.iter().any(|v: &Value| v["type"] == "response" && v["id"] == "a1"))
    {
        lines.push(rig.client.next().await);
    }
    assert_eq!(response(&lines, "a1")["success"], true);
    // The answer comes after the abort: nothing is written for it, and the model is not asked again.
    rig.client.send(&answer(&id, json!({"value": "1"}))).await;
    let state = rig.client.call(r#"{"id":"s2","type":"get_state"}"#).await;
    assert_eq!(state["id"], "s2", "the next line is the get_state response");
    assert_eq!(mock.requests().len(), 1, "the aborted run made no second request");
}

#[tokio::test]
async fn an_unknown_or_repeated_answer_writes_nothing() {
    let (mut rig, mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer("no-such-dialog", json!({"value": "3"}))).await;
    rig.client.send(&answer(&id, json!({"value": "1"}))).await;
    rig.client.until_settled().await;
    assert!(
        mentions(&model_read(&mock), "\"Which?\"=\"Alpha\""),
        "the model got the answer of the dialog with that id, not the unknown one's"
    );
    // Answering the same id again, after it was used, is late: nothing is written for it.
    rig.client.send(&answer(&id, json!({"value": "2"}))).await;
    let state = rig.client.call(r#"{"id":"s3","type":"get_state"}"#).await;
    assert_eq!(state["id"], "s3");
}

#[tokio::test]
async fn end_of_input_with_a_question_open_ends_serve() {
    let (mut rig, mock) = asking_rig(one_question()).await;
    let _line = start_run(&mut rig).await;
    let rest = rig.client.close().await;
    assert!(
        rest.iter().all(|v| v["type"] != "extension_ui_request"),
        "no dialog is opened while shutting down"
    );
    rig.serve.await.expect("serve task").expect("serve ends cleanly");
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn the_request_carries_no_timeout() {
    // Pi's request has a `timeout` only when the caller sets one; the questionnaire never does.
    let (mut rig, _mock) = asking_rig(one_question()).await;
    let line = start_run(&mut rig).await;
    assert!(line.get("timeout").is_none(), "{line}");
    let id = line["id"].as_str().unwrap().to_owned();
    rig.client.send(&answer(&id, json!({"cancelled": true}))).await;
    rig.client.until_settled().await;
}
