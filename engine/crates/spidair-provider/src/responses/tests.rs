//! Unit tests of the Responses provider: the request body (against `tests/fixtures/responses`), the input items' replay
//! and configuration-update placement, and the event stream (recorded-shape SSE fixtures).

use std::collections::BTreeMap;

use serde_json::{Value, json};
use spidair_types::{
    AssistantMessage, ContentBlock, InputModality, Message, Model, Secret, StopReason, StreamRequest, TextContent,
    ThinkingContent, ToolCall, ToolDef, ToolResultMessage, UserMessage,
};

use super::build;
use super::input::{items, normalize_call_id};
use crate::Auth;
use std::sync::{Arc, Mutex};

use crate::CacheOptions;
use crate::cache::Control;
use crate::http::{Cx, Handler, HttpRequest};
use crate::sse::SseDecoder;

const TURN_SSE: &str = include_str!("../../tests/fixtures/responses/turn.sse");
const MID_CONVO_BODY: &str = include_str!("../../tests/fixtures/responses/mid_convo.body.json");

/// `gpt-6-luna` as the `OpenCode` Go catalogue lists it, with the mid-conversation effort switch this port reads.
fn luna(provider: &str, base_url: &str) -> Model {
    Model {
        id: "gpt-6-luna".into(),
        name: "GPT-6 Luna".into(),
        api: "openai-responses".into(),
        provider: provider.into(),
        base_url: base_url.into(),
        reasoning: true,
        input: vec![InputModality::Text, InputModality::Image],
        context_window: 272_000,
        max_tokens: 128_000,
        thinking_level_map: Some(BTreeMap::from([
            ("off".to_owned(), Some("none".to_owned())),
            ("minimal".to_owned(), None),
            ("low".to_owned(), Some("low".to_owned())),
            ("medium".to_owned(), Some("medium".to_owned())),
            ("high".to_owned(), Some("high".to_owned())),
        ])),
        compat: Some(json!({"supportsMidConvoEffort": true})),
        ..Model::default()
    }
}

fn opencode_luna() -> Model {
    luna("opencode-go", "https://opencode.ai/inference/go/openai/v1")
}

fn api_key(key: &str) -> Auth {
    Auth::ApiKey(Secret(key.into()))
}

fn bash_tool() -> ToolDef {
    ToolDef {
        name: "bash".into(),
        description: "Run a command.".into(),
        parameters: json!({"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}),
        constrained_sampling: None,
    }
}

/// An assistant turn of `model_id` made at `level` (the `providerThinkingLevel` the stream records).
fn turn(model_id: &str, level: Option<&str>, content: Vec<ContentBlock>) -> AssistantMessage {
    let mut msg = AssistantMessage {
        content,
        api: "openai-responses".into(),
        provider: "opencode-go".into(),
        model: model_id.into(),
        stop_reason: StopReason::Stop,
        ..AssistantMessage::default()
    };
    if let Some(level) = level {
        msg.extra.insert("providerThinkingLevel".into(), json!(level));
    }
    msg
}

fn reasoning_signature() -> String {
    json!({
        "id": "rs_1",
        "type": "reasoning",
        "summary": [{"type": "summary_text", "text": "Plan the listing."}],
        "encrypted_content": "enc_1",
    })
    .to_string()
}

/// The history of the fixture: a user turn, the luna turn made at medium (reasoning, text, a `bash` call), its result,
/// and a second user turn.
fn fixture_history() -> Vec<Message> {
    let call = ToolCall::new("call_1|fc_1", "bash", json!({"command": "ls"}));
    let reply = turn(
        "gpt-6-luna",
        Some("medium"),
        vec![
            ContentBlock::Thinking(ThinkingContent {
                thinking: "Plan the listing.".into(),
                thinking_signature: Some(reasoning_signature()),
                redacted: None,
            }),
            ContentBlock::Text(TextContent {
                text: "Running ls.".into(),
                text_signature: Some(r#"{"v":1,"id":"msg_1"}"#.into()),
            }),
            ContentBlock::ToolCall(call),
        ],
    );
    vec![
        Message::User(UserMessage::new("list the files")),
        Message::Assistant(reply),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_1|fc_1".into(),
            tool_name: "bash".into(),
            content: vec![ContentBlock::text("a.txt")],
            ..ToolResultMessage::default()
        }),
        Message::User(UserMessage::new("now count them")),
    ]
}

fn request(model: Model, messages: Vec<Message>, thinking: spidair_types::ThinkingLevel) -> StreamRequest {
    StreamRequest {
        model,
        system_prompt: "Be brief.".into(),
        messages,
        tools: vec![bash_tool()],
        thinking,
        session_id: Some("sess-1".into()),
        ..StreamRequest::default()
    }
}

/// The request body and its HTTP request, for the request built with the long cache retention.
fn body_of(req: &StreamRequest, auth: &Auth) -> (Value, HttpRequest) {
    let (http, _) = build(req, auth, true, &Control::default()).expect("the request builds");
    (serde_json::from_slice(&http.body).expect("a JSON body"), http)
}

/// The input items of `req` as its request builds them (the update of its level, the developer instruction).
fn input_of(req: &StreamRequest) -> Vec<Value> {
    let update = super::configuration_update_effort(req, &super::compat(&req.model), false);
    items(req, "developer", update.as_deref())
}

fn is_update(item: &Value) -> bool {
    item["type"] == "configuration_update"
}

/// Runs SSE `text` through the stream of a request made at `provider_level`: the events the stream built, and the
/// result of the stream (an error ends it).
fn decode(model: &Model, provider_level: Option<&str>, text: &str) -> (Result<(), String>, AssistantMessage) {
    let mut stream = super::stream::Stream::new(provider_level.map(str::to_owned));
    let mut cx = Cx::new(model);
    let mut sse = SseDecoder::default();
    let mut events: Vec<_> = sse.push(text.as_bytes());
    events.extend(sse.finish());
    for ev in events {
        if let Err(e) = stream.on_event(ev, &mut cx) {
            return (Err(e), cx.msg().clone());
        }
    }
    let result = stream.finish(&mut cx);
    (result, cx.msg().clone())
}

/// The OpenAI-hosted model, as a key of `sk-` form reaches it.
fn openai_luna() -> Model {
    luna("openai", "https://api.openai.com/v1")
}

#[test]
fn the_request_body_matches_the_fixture() {
    let req = request(opencode_luna(), fixture_history(), spidair_types::ThinkingLevel::High);
    let (body, _) = body_of(&req, &api_key("sk-test"));
    let expected: Value = serde_json::from_str(MID_CONVO_BODY).expect("the fixture is JSON");
    assert_eq!(body, expected);
}

#[test]
fn the_request_goes_to_the_responses_path_with_the_opencode_headers() {
    let req = request(opencode_luna(), fixture_history(), spidair_types::ThinkingLevel::Medium);
    let (_, http) = body_of(&req, &api_key("sk-test"));
    assert_eq!(http.url, "https://opencode.ai/inference/go/openai/v1/responses");
    assert_eq!(http.headers["authorization"].to_str().unwrap(), "Bearer sk-test");
    assert_eq!(http.headers["x-opencode-client"], "spidair");
    assert_eq!(http.headers["x-opencode-session"], "sess-1");
    assert_eq!(http.headers["accept-language"], "en");
}

#[test]
fn a_provider_other_than_opencode_sends_no_opencode_headers() {
    let req = request(
        luna("openai", "https://api.openai.com/v1"),
        fixture_history(),
        spidair_types::ThinkingLevel::Medium,
    );
    let (_, http) = body_of(&req, &api_key("sk-test"));
    assert!(!http.headers.contains_key("x-opencode-session"));
    assert!(!http.headers.contains_key("x-opencode-client"));
}

#[test]
fn a_responses_model_with_the_switch_takes_mid_conversation_effort_and_has_no_settings_version() {
    let mut model = opencode_luna();
    assert!(
        crate::takes_mid_convo_effort(&model),
        "the level rides configuration updates"
    );
    assert_eq!(
        crate::request_settings(&model, "system", &[]),
        None,
        "an older session of the model is not asked about changed request settings"
    );
    model.compat = None;
    assert!(
        !crate::takes_mid_convo_effort(&model),
        "the level is the request's effort"
    );
    model.compat = Some(json!({"supportsMidConvoEffort": true}));
    model.api = "openai-completions".into();
    assert!(
        !crate::takes_mid_convo_effort(&model),
        "the chat completions have no updates"
    );
}

#[test]
fn openai_responses_is_a_served_api() {
    let provider = crate::provider_for(&opencode_luna(), api_key("sk-test"));
    assert!(provider.is_ok(), "the api is served, not refused");
}

#[test]
fn the_reasoning_of_the_same_model_is_replayed_and_another_models_is_dropped() {
    let same = request(opencode_luna(), fixture_history(), spidair_types::ThinkingLevel::Medium);
    let replayed = input_of(&same);
    let reasoning: Vec<&Value> = replayed.iter().filter(|i| i["type"] == "reasoning").collect();
    assert_eq!(reasoning.len(), 1, "the reasoning item is replayed: {replayed:?}");
    assert_eq!(reasoning[0]["encrypted_content"], "enc_1");

    let mut other = opencode_luna();
    other.id = "gpt-5.6-luna".into();
    let dropped = input_of(&request(other, fixture_history(), spidair_types::ThinkingLevel::Medium));
    assert!(
        dropped.iter().all(|i| i["type"] != "reasoning"),
        "another model's reasoning is dropped: {dropped:?}"
    );
    let call = dropped
        .iter()
        .find(|i| i["type"] == "function_call")
        .expect("the call stays");
    assert!(
        call.get("id").is_none(),
        "another model's item id is dropped with it: {call}"
    );
    assert_eq!(call["call_id"], "call_1");
}

#[test]
fn a_call_of_another_provider_gets_a_normalized_id() {
    assert_eq!(normalize_call_id("call_1|fc_1").split('|').next(), Some("call_1"));
    let foreign = normalize_call_id("toolu.abc|item:9");
    let (call, item) = foreign.split_once('|').expect("call and item");
    assert_eq!(call, "toolu_abc");
    assert!(item.starts_with("fc_") && item.len() <= 64, "{item}");
    assert_eq!(normalize_call_id("call.9"), "call_9", "an id without an item part");
}

#[test]
fn a_configuration_update_goes_before_the_turn_it_started_and_after_the_last_one() {
    let input = input_of(&request(
        opencode_luna(),
        fixture_history(),
        spidair_types::ThinkingLevel::High,
    ));
    let kinds: Vec<&str> = input
        .iter()
        .map(|i| i["type"].as_str().or(i["role"].as_str()).unwrap_or_default())
        .collect();
    assert_eq!(
        kinds,
        [
            "developer",
            "user",
            "configuration_update",
            "reasoning",
            "message",
            "function_call",
            "function_call_output",
            "user",
            "configuration_update",
        ]
    );
    assert_eq!(input[2]["reasoning"]["effort"], "medium", "the turn's own level");
    assert_eq!(input[8]["reasoning"]["effort"], "high", "the request's level");
}

#[test]
fn the_request_effort_stays_medium_while_the_level_rides_updates() {
    let (body, _) = body_of(
        &request(opencode_luna(), fixture_history(), spidair_types::ThinkingLevel::High),
        &api_key("sk-test"),
    );
    assert_eq!(body["reasoning"], json!({"effort": "medium", "summary": "auto"}));
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
}

#[test]
fn a_level_change_keeps_the_earlier_items_byte_identical() {
    // Turn one at medium: the user asks, the model answers at medium, the user asks again.
    let first_history = vec![
        Message::User(UserMessage::new("list the files")),
        Message::Assistant(turn(
            "gpt-6-luna",
            Some("medium"),
            vec![
                ContentBlock::Thinking(ThinkingContent {
                    thinking: "Plan the listing.".into(),
                    thinking_signature: Some(reasoning_signature()),
                    redacted: None,
                }),
                ContentBlock::text("Running ls."),
            ],
        )),
        Message::User(UserMessage::new("now count them")),
    ];
    let medium = input_of(&request(
        opencode_luna(),
        first_history.clone(),
        spidair_types::ThinkingLevel::Medium,
    ));
    // Turn two at high: the second answer is made at high, and the user asks a third time.
    let mut at_high = first_history;
    at_high.push(Message::Assistant(turn(
        "gpt-6-luna",
        Some("high"),
        vec![ContentBlock::text("Eight.")],
    )));
    at_high.push(Message::User(UserMessage::new("and the sizes")));
    let high = input_of(&request(opencode_luna(), at_high, spidair_types::ThinkingLevel::High));

    // The medium request ends with its own trailing update; without it, the items are a prefix of the high request.
    let trailing = medium.last().expect("the trailing update");
    assert!(is_update(trailing));
    let before: Vec<String> = medium[..medium.len() - 1].iter().map(Value::to_string).collect();
    let after: Vec<String> = high.iter().map(Value::to_string).collect();
    assert_eq!(&after[..before.len()], &before[..], "the earlier items are unchanged");
    assert_eq!(
        high[before.len()],
        json!({"type": "configuration_update", "reasoning": {"effort": "high"}})
    );
}

#[test]
fn no_two_configuration_updates_are_adjacent() {
    let mut history = fixture_history();
    history.push(Message::Assistant(turn(
        "gpt-6-luna",
        Some("high"),
        vec![ContentBlock::text("Ok.")],
    )));
    history.push(Message::User(UserMessage::new("again")));
    for level in [spidair_types::ThinkingLevel::Medium, spidair_types::ThinkingLevel::High] {
        let input = input_of(&request(opencode_luna(), history.clone(), level));
        for pair in input.windows(2) {
            assert!(
                !(is_update(&pair[0]) && is_update(&pair[1])),
                "two updates in a row: {input:?}"
            );
        }
    }
}

#[test]
fn a_request_at_off_sends_no_update_and_the_off_effort() {
    let (body, _) = body_of(
        &request(opencode_luna(), fixture_history(), spidair_types::ThinkingLevel::Off),
        &api_key("sk-test"),
    );
    assert_eq!(body["reasoning"], json!({"effort": "none"}));
    let input = body["input"].as_array().expect("the input");
    assert!(input.iter().all(|i| !is_update(i)), "no configuration update at off");
}

#[test]
fn sign_in_with_chatgpt_sends_the_level_as_the_request_effort() {
    let req = request(openai_luna(), fixture_history(), spidair_types::ThinkingLevel::High);
    let (body, _) = body_of(&req, &Auth::ApiKey(Secret("eyJhbGciOiJSUzI1NiJ9.token".into())));
    assert_eq!(body["reasoning"], json!({"effort": "high", "summary": "auto"}));
    let input = body["input"].as_array().expect("the input");
    assert!(
        input.iter().all(|i| !is_update(i)),
        "no configuration update under ChatGPT"
    );
    for field in ["max_output_tokens", "prompt_cache_retention"] {
        assert!(body.get(field).is_none(), "{field} is omitted under ChatGPT");
    }
    // An `sk-` key to the same API keeps the updates.
    let (body, _) = body_of(&req, &api_key("sk-test"));
    assert_eq!(body["reasoning"]["effort"], "medium");
    assert!(body["input"].as_array().expect("the input").iter().any(is_update));
}

#[test]
fn a_model_without_the_effort_switch_sends_the_level_as_the_request_effort() {
    let mut model = opencode_luna();
    model.compat = None;
    let (body, _) = body_of(
        &request(model, fixture_history(), spidair_types::ThinkingLevel::High),
        &api_key("sk-test"),
    );
    assert_eq!(body["reasoning"]["effort"], "high");
    assert!(
        body["input"]
            .as_array()
            .expect("the input")
            .iter()
            .all(|i| !is_update(i))
    );
}

#[test]
fn a_user_image_is_an_input_image_and_a_tool_image_is_text_for_a_model_without_images() {
    let image = ContentBlock::image("QUJD", "image/png");
    let messages = vec![
        Message::User(UserMessage::new(vec![ContentBlock::text("look"), image.clone()])),
        Message::Assistant(turn(
            "gpt-6-luna",
            None,
            vec![ContentBlock::ToolCall(ToolCall::new(
                "call_9|fc_9",
                "read",
                json!({"path": "a"}),
            ))],
        )),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_9|fc_9".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("see"), image],
            ..ToolResultMessage::default()
        }),
    ];
    let items_of = |model: Model| input_of(&request(model, messages.clone(), spidair_types::ThinkingLevel::Off));
    let with_images = items_of(opencode_luna());
    assert_eq!(
        with_images[1]["content"][1],
        json!({"type": "input_image", "detail": "auto", "image_url": "data:image/png;base64,QUJD"})
    );
    assert_eq!(with_images[3]["type"], "function_call_output");
    assert_eq!(
        with_images[3]["output"][0],
        json!({"type": "input_text", "text": "see"})
    );
    assert_eq!(with_images[3]["output"][1]["type"], "input_image");
    let mut text_only = opencode_luna();
    text_only.input = vec![InputModality::Text];
    let text = items_of(text_only);
    assert_eq!(
        text[1]["content"][1]["text"],
        "(image omitted: model does not support images)"
    );
    assert_eq!(
        text[3]["output"],
        "see\n(tool image omitted: model does not support images)"
    );
}

/// The fixture turn read at medium: its message, and the result of the stream.
fn fixture_turn() -> AssistantMessage {
    let (result, msg) = decode(&opencode_luna(), Some("medium"), TURN_SSE);
    assert_eq!(result, Ok(()));
    msg
}

#[test]
fn the_stream_reads_a_turn_into_reasoning_text_and_a_call() {
    let msg = fixture_turn();
    assert_eq!(msg.response_id.as_deref(), Some("resp_1"));
    assert_eq!(msg.stop_reason, StopReason::ToolUse, "a call makes it a tool turn");
    assert_eq!(msg.raw_stop_reason.as_deref(), Some("completed"));
    let [thinking, text, call] = msg.content.as_slice() else {
        panic!("three blocks: {:?}", msg.content);
    };
    let ContentBlock::Thinking(thinking) = thinking else {
        panic!("a thinking block first");
    };
    assert_eq!(thinking.thinking, "Plan the call.", "the summary parts joined");
    let item: Value = serde_json::from_str(thinking.thinking_signature.as_deref().expect("the item")).unwrap();
    assert_eq!(item["encrypted_content"], "enc_1", "the reasoning item is kept whole");
    assert_eq!(text.as_text(), Some("Let me check."));
    let ContentBlock::Text(text) = text else {
        panic!("a text block")
    };
    let signature: Value = serde_json::from_str(text.text_signature.as_deref().expect("the signature")).unwrap();
    assert_eq!(
        signature,
        json!({"v": 1, "id": "msg_1"}),
        "the item id keeps the text's identity"
    );
    let ContentBlock::ToolCall(call) = call else {
        panic!("a call last");
    };
    assert_eq!(call.id, "call_1|fc_1");
    assert_eq!(call.name, "bash");
    assert_eq!(call.arguments, json!({"command": "echo hi"}));
    assert_eq!(call.arguments_error, None);
}

#[test]
fn the_stream_reads_the_usage_and_the_level_of_a_turn() {
    let msg = fixture_turn();
    assert_eq!(msg.usage.input, 200, "the cached tokens are not input");
    assert_eq!(msg.usage.cache_read, 1000);
    assert_eq!(msg.usage.output, 80);
    assert_eq!(msg.usage.reasoning, Some(40));
    assert_eq!(msg.usage.total_tokens, 1280);
    assert_eq!(
        msg.extra["providerThinkingLevel"], "medium",
        "the level the turn was made at"
    );
}

#[test]
fn a_turn_without_a_level_records_none() {
    let (result, msg) = decode(&opencode_luna(), None, TURN_SSE);
    assert_eq!(result, Ok(()));
    assert!(!msg.extra.contains_key("providerThinkingLevel"));
}

#[test]
fn a_length_limit_stops_the_turn_without_an_error() {
    let sse = "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"r\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"}}}\n\n";
    let (result, msg) = decode(&opencode_luna(), None, sse);
    assert_eq!(result, Ok(()));
    assert_eq!(msg.stop_reason, StopReason::Length);
    assert_eq!(msg.raw_stop_reason.as_deref(), Some("incomplete.max_output_tokens"));
}

#[test]
fn an_incomplete_turn_for_another_reason_is_an_error() {
    let sse = "data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"content_filter\"}}}\n\n";
    let (result, _) = decode(&opencode_luna(), None, sse);
    assert_eq!(result, Err("Response incomplete: content_filter".to_owned()));
}

#[test]
fn a_failed_response_ends_the_stream_with_its_error() {
    let sse = "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"boom\"}}}\n\n";
    let (result, _) = decode(&opencode_luna(), None, sse);
    assert_eq!(result, Err("server_error: boom".to_owned()));
}

#[test]
fn an_error_event_ends_the_stream_with_its_code_and_message() {
    let sse = "data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\",\"message\":\"Too many requests\"}\n\n";
    let (result, _) = decode(&opencode_luna(), None, sse);
    assert_eq!(
        result,
        Err("Error Code rate_limit_exceeded: Too many requests".to_owned())
    );
}

#[test]
fn a_stream_without_a_terminal_event_is_an_error() {
    let cut = TURN_SSE
        .split("event: response.completed")
        .next()
        .expect("the cut point");
    let (result, _) = decode(&opencode_luna(), None, cut);
    assert_eq!(
        result,
        Err("OpenAI Responses stream ended before a terminal response event".to_owned())
    );
}

#[test]
fn a_completed_response_with_an_unfinished_tool_call_is_an_error() {
    let sse = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc_1\",\"call_id\":\"call_1\",\"name\":\"bash\",\"arguments\":\"\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_1\",\"output_index\":0,\"delta\":\"{}\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\"}}\n\n",
    );
    let (result, _) = decode(&opencode_luna(), None, sse);
    assert_eq!(
        result,
        Err("OpenAI Responses stream completed with an unfinished tool call".to_owned())
    );
}

#[test]
fn a_summary_of_several_parts_is_joined_by_blank_lines() {
    let sse = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_2\"}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"output_index\":0,\"delta\":\"First.\"}\n\n",
        "data: {\"type\":\"response.reasoning_summary_part.done\",\"output_index\":0}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"output_index\":0,\"delta\":\"Second.\"}\n\n",
        "data: {\"type\":\"response.reasoning_summary_part.done\",\"output_index\":0}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"reasoning\",\"id\":\"rs_2\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"First.\"},{\"type\":\"summary_text\",\"text\":\"Second.\"}]}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
    );
    let (result, msg) = decode(&opencode_luna(), None, sse);
    assert_eq!(result, Ok(()));
    assert_eq!(msg.text(), "", "no text block");
    let ContentBlock::Thinking(t) = &msg.content[0] else {
        panic!("a thinking block");
    };
    assert_eq!(t.thinking, "First.\n\nSecond.", "the parts joined as Pi's summary");
}

#[test]
fn an_edited_earlier_item_is_a_prompt_cache_bust_and_an_appended_turn_is_not() {
    let told = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&told);
    let control = Control::new(
        CacheOptions {
            notify: Some(Arc::new(move |text: &str, _: crate::cache::BustCause| {
                sink.lock().unwrap().push(text.to_owned());
            })),
            ..CacheOptions::default()
        },
        "openai-responses",
    );
    let level = spidair_types::ThinkingLevel::High;
    // The first turn is long enough that re-processing everything after it is over the tail tolerance.
    let long = |last: &str| Message::User(UserMessage::new(format!("{}{last}", "list the files ".repeat(900))));
    let mut history = fixture_history();
    history[0] = long("now");
    let key = api_key("sk-test");
    let first = build(&request(opencode_luna(), history.clone(), level), &key, true, &control);
    first.expect("the request builds");
    history.push(Message::User(UserMessage::new("and the sizes")));
    build(&request(opencode_luna(), history.clone(), level), &key, true, &control).expect("the request builds");
    assert!(told.lock().unwrap().is_empty(), "an appended turn keeps the prefix");
    history[0] = long("then");
    build(&request(opencode_luna(), history, level), &key, true, &control).expect("the request builds");
    let told = told.lock().unwrap().clone();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("Prompt cache will be busted"), "{told:?}");
}
