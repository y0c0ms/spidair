//! The Gemini request body and the stream chunks (`google/wire.rs`), read back from the scripted server: what the
//! transport sent, and the events and error text it read.

use std::collections::BTreeMap;

use crate::common::{Mock, Reply, collect, data, last};
use crate::google::{API, SIG, chunk, finish, gemini, provider, request, usage};
use serde_json::{Value, json};
use spidair_types::{
    AssistantEvent, AssistantMessage, ConstrainedSampling, ContentBlock, Model, StopReason, StrictMode, ThinkingLevel,
    ToolCall, ToolDef, ToolResultMessage, UserContent, UserMessage,
};

/// A thinking level map: the provider value of each level (`None`: the level is not supported).
type LevelMap = BTreeMap<String, Option<String>>;

/// A tool of the test schema, with the given strict-sampling mode (none: non-strict).
fn tool(name: &str, parameters: Value, strict: Option<StrictMode>) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: format!("{name} things"),
        parameters,
        constrained_sampling: strict.map(|mode| ConstrainedSampling::JsonSchema { strict: mode }),
    }
}

/// An assistant turn that calls each of `calls`.
fn calls_turn(model: &Model, calls: Vec<ToolCall>) -> AssistantMessage {
    AssistantMessage {
        api: API.into(),
        provider: "google".into(),
        model: model.id.clone(),
        content: calls.into_iter().map(ContentBlock::ToolCall).collect(),
        stop_reason: StopReason::ToolUse,
        ..AssistantMessage::default()
    }
}

fn result(id: &str, name: &str, content: Vec<ContentBlock>) -> ToolResultMessage {
    ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: name.into(),
        content,
        ..ToolResultMessage::default()
    }
}

#[tokio::test]
async fn a_mapped_thinking_level_is_named_as_the_model_maps_it() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let mut m = gemini(&mock.url, "gemini-3-pro");
    m.thinking_level_map = Some(BTreeMap::from([("high".to_owned(), Some("medium".to_owned()))]));
    let mut req = request(&m);
    req.thinking = ThinkingLevel::High;
    collect(provider(&m).as_ref(), req).await;
    assert_eq!(
        mock.seen()[0].body["generationConfig"]["thinkingConfig"],
        json!({"includeThoughts": true, "thinkingLevel": "MEDIUM"})
    );
}

#[tokio::test]
async fn thinking_off_is_a_zero_budget_unless_the_model_cannot_switch_off() {
    // (model, its thinking level map, the thinkingConfig Google gets with thinking off)
    let cases: [(&str, Option<LevelMap>, Value); 3] = [
        ("gemini-3-pro", None, json!({"thinkingBudget": 0})),
        (
            "gemini-2.5-pro",
            Some(BTreeMap::from([("off".to_owned(), None)])),
            json!({"thinkingBudget": 0}),
        ),
        (
            "gemini-3-pro",
            Some(BTreeMap::from([("off".to_owned(), None)])),
            json!({"thinkingLevel": "MINIMAL"}),
        ),
    ];
    for (id, map, expected) in cases {
        let mock = Mock::start(vec![Reply::Sse(vec![
            chunk(&json!([{"text": "x"}])),
            finish("STOP", &usage()),
        ])])
        .await;
        let mut m = gemini(&mock.url, id);
        m.thinking_level_map = map;
        let mut req = request(&m);
        req.thinking = ThinkingLevel::Off;
        collect(provider(&m).as_ref(), req).await;
        assert_eq!(
            mock.seen()[0].body["generationConfig"]["thinkingConfig"],
            expected,
            "{id}"
        );
    }
}

#[tokio::test]
async fn a_property_named_const_keeps_its_name_and_a_const_in_a_schema_becomes_an_enum() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let mut req = request(&m);
    req.tools = vec![tool(
        "read",
        json!({
            "type": "object",
            "properties": {"const": "x", "k": {"const": "a"}},
            "contentSchema": {"const": "b"}
        }),
        None,
    )];
    collect(provider(&m).as_ref(), req).await;
    assert_eq!(
        mock.seen()[0].body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
        json!({
            "type": "object",
            "properties": {"const": "x", "k": {"enum": ["a"]}},
            "contentSchema": {"enum": ["b"]}
        })
    );
}

#[tokio::test]
async fn a_tool_that_prefers_strict_sampling_is_sent_plain_where_the_model_cannot_sample_strictly() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let schema = json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]});
    let mut req = request(&m);
    req.tools = vec![tool("read", schema.clone(), Some(StrictMode::Prefer))];
    let events = collect(provider(&m).as_ref(), req).await;
    assert_eq!(last(&events).0.text(), "x", "the request is sent");
    let body = &mock.seen()[0].body;
    assert_eq!(
        body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
        schema
    );
    assert!(body.get("toolConfig").is_none());
}

#[tokio::test]
async fn one_strict_tool_sends_validated_mode_for_all_tools() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-3-flash-preview");
    let schema = json!({
        "type": "object",
        "properties": {"path": {"type": "string"}},
        "required": ["path"],
        "additionalProperties": false
    });
    let mut req = request(&m);
    req.tools = vec![
        tool("read", json!({"type": "object", "properties": {}}), None),
        tool("write", schema, Some(StrictMode::Require)),
    ];
    collect(provider(&m).as_ref(), req).await;
    assert_eq!(
        mock.seen()[0].body["toolConfig"],
        json!({"functionCallingConfig": {"mode": "VALIDATED"}})
    );
}

#[tokio::test]
async fn a_user_image_is_sent_beside_its_text() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let mut req = request(&m);
    req.messages = vec![
        UserMessage::new(UserContent::Blocks(vec![
            ContentBlock::text("look"),
            ContentBlock::image("R0lG", "image/gif"),
        ]))
        .into(),
    ];
    collect(provider(&m).as_ref(), req).await;
    assert_eq!(
        mock.seen()[0].body["contents"][0]["parts"],
        json!([{"text": "look"}, {"inlineData": {"mimeType": "image/gif", "data": "R0lG"}}])
    );
}

#[tokio::test]
async fn an_assistant_text_is_sent_unless_it_is_blank_and_unsigned() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let mut req = request(&m);
    let answer = AssistantMessage {
        api: API.into(),
        provider: "google".into(),
        model: m.id.clone(),
        content: vec![
            ContentBlock::text("answer"),
            ContentBlock::text("   "),
            ContentBlock::Text(spidair_types::TextContent {
                text: String::new(),
                text_signature: Some(SIG.into()),
            }),
        ],
        stop_reason: StopReason::Stop,
        ..AssistantMessage::default()
    };
    req.messages.push(answer.into());
    req.messages.push(UserMessage::new("again").into());
    collect(provider(&m).as_ref(), req).await;
    assert_eq!(
        mock.seen()[0].body["contents"][1],
        json!({"role": "model", "parts": [
            {"text": "answer"},
            {"text": "", "thoughtSignature": SIG},
        ]})
    );
}

#[tokio::test]
async fn a_tool_result_without_content_has_an_empty_output() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-3-flash-preview");
    let mut req = request(&m);
    req.messages
        .push(calls_turn(&m, vec![ToolCall::new("c1", "read", json!({}))]).into());
    req.messages.push(result("c1", "read", vec![]).into());
    collect(provider(&m).as_ref(), req).await;
    assert_eq!(
        mock.seen()[0].body["contents"][2]["parts"][0],
        json!({"functionResponse": {"name": "read", "response": {"output": ""}, "id": "c1"}})
    );
}

#[tokio::test]
async fn the_function_responses_of_one_turn_share_one_user_content() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-3-flash-preview");
    let mut req = request(&m);
    req.messages.push(
        calls_turn(
            &m,
            vec![
                ToolCall::new("c1", "read", json!({})),
                ToolCall::new("c2", "read", json!({})),
            ],
        )
        .into(),
    );
    req.messages
        .push(result("c1", "read", vec![ContentBlock::text("one")]).into());
    req.messages
        .push(result("c2", "read", vec![ContentBlock::text("two")]).into());
    collect(provider(&m).as_ref(), req).await;
    let contents = mock.seen()[0].body["contents"].clone();
    assert_eq!(contents.as_array().unwrap().len(), 3, "{contents}");
    assert_eq!(contents[2]["parts"][0]["functionResponse"]["id"], "c1");
    assert_eq!(contents[2]["parts"][1]["functionResponse"]["id"], "c2");
}

#[tokio::test]
async fn a_function_response_does_not_join_a_user_text_message() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-3-flash-preview");
    let mut req = request(&m);
    // Two panes: the other pane's user text closed the call, and this pane's result comes after it.
    req.messages
        .push(calls_turn(&m, vec![ToolCall::new("c9", "read", json!({}))]).into());
    req.messages.push(UserMessage::new("from the other pane").into());
    req.messages
        .push(result("c9", "read", vec![ContentBlock::text("late")]).into());
    collect(provider(&m).as_ref(), req).await;
    let contents = mock.seen()[0].body["contents"].clone();
    assert_eq!(contents.as_array().unwrap().len(), 4, "{contents}");
    assert_eq!(contents[2]["parts"][0]["functionResponse"]["id"], "c9");
    assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 1, "{contents}");
    assert_eq!(
        contents[3],
        json!({"role": "user", "parts": [{"text": "from the other pane"}]})
    );
}

#[tokio::test]
async fn a_result_without_its_call_is_sent_as_user_text_not_as_a_function_response() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-3-flash-preview");
    let mut req = request(&m);
    req.messages
        .push(result("c9", "read", vec![ContentBlock::text("late")]).into());
    collect(provider(&m).as_ref(), req).await;
    let contents = mock.seen()[0].body["contents"].clone();
    assert_eq!(contents.as_array().unwrap().len(), 2, "{contents}");
    assert_eq!(contents[0], json!({"role": "user", "parts": [{"text": "hi"}]}));
    assert_eq!(contents[1]["role"], "user");
    assert!(!contents.to_string().contains("functionResponse"), "{contents}");
    assert!(contents[1].to_string().contains("late"), "{contents}");
}

#[tokio::test]
async fn an_image_result_is_nested_only_from_gemini_three_and_only_otherwise_gets_its_own_turn() {
    // Gemini 2.5: the text result gets no image turn of its own (no image in it), and the image result gets one.
    for (id, image, turns) in [
        ("gemini-2.5-flash", false, 3),
        ("gemini-2.5-flash", true, 4),
        ("gemini-3-flash-preview", true, 3),
    ] {
        let mock = Mock::start(vec![Reply::Sse(vec![
            chunk(&json!([{"text": "x"}])),
            finish("STOP", &usage()),
        ])])
        .await;
        let m = gemini(&mock.url, id);
        let mut req = request(&m);
        req.messages
            .push(calls_turn(&m, vec![ToolCall::new("c1", "read", json!({}))]).into());
        let content = if image {
            vec![ContentBlock::image("R0lG", "image/gif")]
        } else {
            vec![ContentBlock::text("ok")]
        };
        req.messages.push(result("c1", "read", content).into());
        collect(provider(&m).as_ref(), req).await;
        let contents = mock.seen()[0].body["contents"].clone();
        assert_eq!(
            contents.as_array().unwrap().len(),
            turns,
            "{id} image={image}: {contents}"
        );
    }
}

/// Two `read` calls of one turn, the first of an image: the second answer started a turn of its own behind the image.
#[tokio::test]
async fn an_image_among_parallel_results_does_not_split_the_answers() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let mut req = request(&m);
    let calls = ["c1", "c2", "c3"].map(|id| ToolCall::new(id, "read", json!({})));
    req.messages.push(calls_turn(&m, calls.to_vec()).into());
    let image = || vec![ContentBlock::image("R0lG", "image/gif")];
    req.messages.push(result("c1", "read", image()).into());
    req.messages
        .push(result("c2", "read", vec![ContentBlock::text("ok")]).into());
    req.messages.push(result("c3", "read", image()).into());
    collect(provider(&m).as_ref(), req).await;
    let contents = mock.seen()[0].body["contents"].clone();
    let turns = contents.as_array().unwrap();
    assert_eq!(turns.len(), 4, "prompt, calls, answers, images: {contents}");
    let answers = turns[2]["parts"].as_array().unwrap();
    assert_eq!(
        answers.iter().filter(|p| p.get("functionResponse").is_some()).count(),
        3,
        "{contents}"
    );
    assert_eq!(
        turns[3]["parts"].as_array().unwrap().len(),
        3,
        "the text and two images: {contents}"
    );
}

#[tokio::test]
async fn the_image_turn_of_a_gemini_two_result_holds_no_function_response() {
    // Two calls of one turn; the first result is an image, which Gemini 2.5 takes only in a user turn of its own.
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let mut req = request(&m);
    let calls = ["c1", "c2"].map(|id| ToolCall::new(id, "read", json!({})));
    req.messages.push(calls_turn(&m, calls.into()).into());
    req.messages
        .push(result("c1", "read", vec![ContentBlock::image("R0lG", "image/gif")]).into());
    req.messages
        .push(result("c2", "read", vec![ContentBlock::text("ok")]).into());
    collect(provider(&m).as_ref(), req).await;
    let contents = mock.seen()[0].body["contents"].clone();
    let turns = contents.as_array().unwrap();
    let responses: Vec<usize> = turns
        .iter()
        .map(|turn| {
            let parts = turn["parts"].as_array().unwrap();
            let count = parts.iter().filter(|p| p.get("functionResponse").is_some()).count();
            assert!(count == 0 || count == parts.len(), "a mixed turn: {turn}");
            count
        })
        .collect();
    assert_eq!(responses.iter().sum::<usize>(), 2, "both results are sent: {contents}");
}

#[tokio::test]
async fn each_tool_call_opens_its_own_block_numbered_after_the_one_before() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        data(&json!({"candidates": [{"content": {"parts": [
            {"functionCall": {"name": "read", "args": {}}},
            {"functionCall": {"name": "read", "args": {"n": 2}}},
        ]}}]})),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let indices: Vec<usize> = events
        .iter()
        .filter_map(|e| match e {
            AssistantEvent::ToolCallEnd { content_index, .. } => Some(*content_index),
            _ => None,
        })
        .collect();
    assert_eq!(indices, [0, 1]);
}

#[tokio::test]
async fn a_tool_call_id_is_the_provider_id_unless_it_is_empty_or_already_used() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        data(&json!({"candidates": [{"content": {"parts": [
            {"functionCall": {"name": "read", "args": {}, "id": "call_a"}},
            {"functionCall": {"name": "read", "args": {"n": 2}, "id": "call_a"}},
            {"functionCall": {"name": "read", "args": {"n": 3}, "id": ""}},
            {"functionCall": {"name": "read", "args": {"n": 4}, "id": "call_b"}},
        ]}}]})),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let ids: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            AssistantEvent::ToolCallEnd { tool_call, .. } => Some(tool_call.id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 4);
    assert_eq!(ids[0], "call_a");
    assert!(ids[1].starts_with("read_") && ids[1] != "call_a", "{ids:?}");
    assert!(ids[2].starts_with("read_") && !ids[2].is_empty(), "{ids:?}");
    assert_eq!(ids[3], "call_b");
}

#[tokio::test]
async fn a_stream_that_ends_without_a_finish_reason_counts_its_chunks_exactly() {
    for (n, expected) in [(1, "1 chunk"), (2, "2 chunks")] {
        let chunks = (0..n).map(|_| chunk(&json!([{"text": "cut"}]))).collect();
        let mock = Mock::start(vec![Reply::Sse(chunks)]).await;
        let m = gemini(&mock.url, "gemini-2.5-flash");
        let events = collect(provider(&m).as_ref(), request(&m)).await;
        assert_eq!(
            last(&events).0.error_message.as_deref(),
            Some(format!("Google stream ended without a finish reason after receiving {expected}").as_str())
        );
    }
}

#[tokio::test]
async fn a_blocked_prompt_names_its_reason_its_message_and_its_ratings() {
    let one = data(&json!({"promptFeedback": {
        "blockReason": "SAFETY",
        "blockReasonMessage": "",
        "safetyRatings": [{"category": "HARM_CATEGORY_HATE_SPEECH", "probability": "LOW"}]
    }}));
    let two = data(&json!({"promptFeedback": {
        "blockReason": "SAFETY",
        "blockReasonMessage": "Policy",
        "safetyRatings": [
            {"category": "HARM_CATEGORY_HATE_SPEECH", "probability": "HIGH"},
            {"category": "HARM_CATEGORY_DANGEROUS_CONTENT"}
        ]
    }}));
    let mock = Mock::start(vec![Reply::Sse(vec![one]), Reply::Sse(vec![two])]).await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    assert_eq!(
        last(&events).0.error_message.as_deref(),
        Some("Google prompt blocked: SAFETY. Safety rating: HARM_CATEGORY_HATE_SPEECH (LOW)")
    );
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    assert_eq!(
        last(&events).0.error_message.as_deref(),
        Some(
            "Google prompt blocked: SAFETY. Policy. Safety ratings: HARM_CATEGORY_HATE_SPEECH (HIGH), HARM_CATEGORY_DANGEROUS_CONTENT"
        )
    );
}

#[tokio::test]
async fn a_finish_reason_names_its_detail_only_when_the_provider_gave_one() {
    let cases = [
        ("SAFETY", None, "Gemini blocked the response (finishReason SAFETY)"),
        (
            "SAFETY",
            Some("bad"),
            "Gemini blocked the response (finishReason SAFETY): bad",
        ),
        ("OTHER", None, "Provider stopped with: OTHER"),
        ("OTHER", Some("bad"), "Provider stopped with: OTHER: bad"),
    ];
    for (reason, detail, expected) in cases {
        let mut candidate = json!({"finishReason": reason});
        if let Some(d) = detail {
            candidate["finishMessage"] = json!(d);
        }
        let mock = Mock::start(vec![Reply::Sse(vec![data(&json!({"candidates": [candidate]}))])]).await;
        let m = gemini(&mock.url, "gemini-2.5-flash");
        let events = collect(provider(&m).as_ref(), request(&m)).await;
        assert_eq!(last(&events).0.error_message.as_deref(), Some(expected), "{reason}");
    }
}
