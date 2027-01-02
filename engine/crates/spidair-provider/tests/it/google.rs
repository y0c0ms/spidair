//! The Gemini API transport (`google-generative-ai`) against a scripted server replaying Pi-shaped chunks.

#![expect(clippy::unwrap_used, reason = "helpers fail the test on errors")]

use crate::common;

use common::{Mock, Reply, collect, data, last, model};
use serde_json::{Value, json};
use spidair_provider::{Auth, provider_for};
use spidair_types::{
    AssistantEvent, AssistantMessage, CancelToken, ContentBlock, Model, Provider, Secret, StopReason, StreamRequest,
    ThinkingLevel, ToolCall, ToolDef, ToolResultMessage, UserMessage,
};

pub(crate) const API: &str = "google-generative-ai";
const KEY: &str = "FAKE-GEMINI-KEY-0001";
/// Valid base64, as Google's signatures are.
pub(crate) const SIG: &str = "c2lnbmF0dXJlLTE=";

pub(crate) fn gemini(url: &str, id: &str) -> Model {
    Model {
        id: id.into(),
        provider: "google".into(),
        base_url: format!("{url}/v1beta"),
        ..model(API, url)
    }
}

pub(crate) fn provider(m: &Model) -> std::sync::Arc<dyn Provider> {
    provider_for(m, Auth::ApiKey(Secret(KEY.into()))).unwrap()
}

pub(crate) fn request(m: &Model) -> StreamRequest {
    let mut req = StreamRequest::new(m.clone());
    req.messages = vec![UserMessage::new("hi").into()];
    req
}

pub(crate) fn chunk(parts: &Value) -> String {
    data(&json!({"responseId": "r1", "candidates": [{"content": {"role": "model", "parts": parts}}]}))
}

pub(crate) fn finish(reason: &str, usage: &Value) -> String {
    data(&json!({"candidates": [{"finishReason": reason}], "usageMetadata": usage}))
}

pub(crate) fn usage() -> Value {
    json!({"promptTokenCount": 100, "cachedContentTokenCount": 30, "candidatesTokenCount": 10, "thoughtsTokenCount": 5, "totalTokenCount": 115})
}

#[tokio::test]
async fn text_and_request_shape() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "Hi, "}])),
        chunk(&json!([{"text": "there"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let mut req = request(&m);
    req.system_prompt = "be brief".into();
    req.temperature = Some(0.5);
    req.max_tokens = Some(99);
    let events = collect(provider(&m).as_ref(), req).await;
    assert_eq!(events[0], AssistantEvent::Start);
    let (msg, _) = last(&events);
    assert_eq!(msg.text(), "Hi, there");
    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(msg.raw_stop_reason.as_deref(), Some("STOP"));
    assert_eq!(msg.response_id.as_deref(), Some("r1"));
    assert!(matches!(events.last(), Some(AssistantEvent::Done { .. })));
    let seen = &mock.seen()[0];
    assert_eq!(
        seen.path,
        "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
    );
    assert_eq!(
        seen.body["contents"],
        json!([{"role": "user", "parts": [{"text": "hi"}]}])
    );
    assert_eq!(seen.body["systemInstruction"], json!({"parts": [{"text": "be brief"}]}));
    assert_eq!(seen.body["generationConfig"]["temperature"], 0.5);
    assert_eq!(seen.body["generationConfig"]["maxOutputTokens"], 99);
    // 2.5 models: no thinking requested -> budget 0
    assert_eq!(
        seen.body["generationConfig"]["thinkingConfig"],
        json!({"thinkingBudget": 0})
    );
}

#[tokio::test]
async fn key_only_in_the_api_key_header() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let seen = &mock.seen()[0];
    assert_eq!(seen.headers["x-goog-api-key"], KEY);
    assert!(!seen.headers.contains_key("authorization"));
    assert!(!seen.path.contains(KEY));
    assert!(!seen.body.to_string().contains(KEY));
    assert!(!serde_json::to_string(&events).unwrap().contains(KEY));
}

#[tokio::test]
async fn thinking_signature_is_sent_back() {
    let mock = Mock::start(vec![
        Reply::Sse(vec![
            chunk(&json!([{"text": "pondering", "thought": true}])),
            chunk(&json!([{"text": " more", "thought": true, "thoughtSignature": SIG}])),
            chunk(&json!([{"text": "answer", "thoughtSignature": "dGV4dC1zaWc="}])),
            finish("STOP", &usage()),
        ]),
        Reply::Sse(vec![chunk(&json!([{"text": "ok"}])), finish("STOP", &usage())]),
    ])
    .await;
    let m = gemini(&mock.url, "gemini-3-flash-preview");
    let p = provider(&m);
    let mut req = request(&m);
    req.thinking = ThinkingLevel::High;
    let events = collect(p.as_ref(), req.clone()).await;
    let (msg, _) = last(&events);
    assert!(events.contains(&AssistantEvent::ThinkingDelta {
        content_index: 0,
        delta: "pondering".into()
    }));
    assert!(events.contains(&AssistantEvent::ThinkingEnd {
        content_index: 0,
        thinking_signature: Some(SIG.into()),
        redacted: None
    }));
    assert_eq!(msg.text(), "answer");
    let cfg = &mock.seen()[0].body["generationConfig"]["thinkingConfig"];
    assert_eq!(*cfg, json!({"includeThoughts": true, "thinkingLevel": "HIGH"}));

    req.messages.push(msg.clone().into());
    req.messages.push(UserMessage::new("again").into());
    collect(p.as_ref(), req).await;
    let contents = &mock.seen()[1].body["contents"];
    assert_eq!(
        contents[1],
        json!({"role": "model", "parts": [
            {"thought": true, "text": "pondering more", "thoughtSignature": SIG},
            {"text": "answer", "thoughtSignature": "dGV4dC1zaWc="},
        ]})
    );
}

#[tokio::test]
async fn budget_models_get_a_budget() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-pro");
    let mut req = request(&m);
    req.thinking = ThinkingLevel::Medium;
    collect(provider(&m).as_ref(), req).await;
    assert_eq!(
        mock.seen()[0].body["generationConfig"]["thinkingConfig"],
        json!({"includeThoughts": true, "thinkingBudget": 8192})
    );
}

fn tool_def() -> ToolDef {
    ToolDef {
        name: "read".into(),
        description: "reads".into(),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}, "k": {"const": "a"}}}),
        constrained_sampling: None,
    }
}

#[tokio::test]
async fn tool_round_trip_with_signature_and_image_result() {
    let mock = Mock::start(vec![
        Reply::Sse(vec![
            chunk(&json!([{"functionCall": {"name": "read", "args": {"path": "a.png"}}, "thoughtSignature": SIG}])),
            finish("STOP", &usage()),
        ]),
        Reply::Sse(vec![chunk(&json!([{"text": "seen"}])), finish("STOP", &usage())]),
    ])
    .await;
    let m = gemini(&mock.url, "gemini-3-flash-preview");
    let p = provider(&m);
    let mut req = request(&m);
    req.tools = vec![tool_def()];
    let events = collect(p.as_ref(), req.clone()).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    let call: &ToolCall = msg.tool_calls().next().unwrap();
    assert_eq!(call.arguments, json!({"path": "a.png"}));
    assert_eq!(call.thought_signature.as_deref(), Some(SIG));
    assert!(call.id.starts_with("read_"));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AssistantEvent::ToolCallStart { name, .. } if name == "read"))
    );
    let decl = &mock.seen()[0].body["tools"][0]["functionDeclarations"][0];
    assert_eq!(decl["name"], "read");
    assert_eq!(decl["parametersJsonSchema"]["properties"]["k"], json!({"enum": ["a"]}));

    req.messages.push(msg.clone().into());
    req.messages.push(
        ToolResultMessage {
            tool_call_id: call.id.clone(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("an image"), ContentBlock::image("R0lG", "image/gif")],
            ..ToolResultMessage::default()
        }
        .into(),
    );
    let events = collect(p.as_ref(), req).await;
    assert_eq!(last(&events).0.text(), "seen");
    let contents = mock.seen()[1].body["contents"].clone();
    assert_eq!(
        contents[1],
        json!({"role": "model", "parts": [{
            "functionCall": {"name": "read", "args": {"path": "a.png"}, "id": call.id},
            "thoughtSignature": SIG
        }]})
    );
    assert_eq!(
        contents[2],
        json!({"role": "user", "parts": [{"functionResponse": {
            "name": "read",
            "response": {"output": "an image"},
            "parts": [{"inlineData": {"mimeType": "image/gif", "data": "R0lG"}}],
            "id": call.id
        }}]})
    );
}

#[tokio::test]
async fn old_gemini_gets_image_in_its_own_turn_and_no_ids() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("STOP", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let mut req = request(&m);
    let mut call = ToolCall::new("c1", "read", json!({}));
    call.thought_signature = Some("not base64!".into());
    req.messages.push(
        AssistantMessage {
            api: API.into(),
            provider: "google".into(),
            model: m.id.clone(),
            content: vec![ContentBlock::ToolCall(call)],
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        }
        .into(),
    );
    req.messages.push(
        ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::image("R0lG", "image/gif")],
            ..ToolResultMessage::default()
        }
        .into(),
    );
    collect(provider(&m).as_ref(), req).await;
    let contents = mock.seen()[0].body["contents"].clone();
    // an invalid signature is dropped, no id for Gemini 2
    assert_eq!(
        contents[1]["parts"][0],
        json!({"functionCall": {"name": "read", "args": {}}})
    );
    assert_eq!(
        contents[2]["parts"][0],
        json!({"functionResponse": {"name": "read", "response": {"output": "(see attached image)"}}})
    );
    assert_eq!(contents[3]["parts"][0], json!({"text": "Tool result image:"}));
    assert_eq!(contents[3]["parts"][1]["inlineData"]["data"], "R0lG");
}

#[tokio::test]
async fn safety_blocks_end_in_errors() {
    // the prompt itself is blocked
    let blocked = data(&json!({"promptFeedback": {
        "blockReason": "PROHIBITED_CONTENT",
        "safetyRatings": [{"category": "HARM_CATEGORY_DANGEROUS_CONTENT", "probability": "HIGH"}]
    }}));
    let mock = Mock::start(vec![Reply::Sse(vec![blocked])]).await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let (msg, retryable) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert!(!retryable);
    let text = msg.error_message.as_deref().unwrap();
    assert!(text.contains("prompt blocked: PROHIBITED_CONTENT"), "{text}");
    assert!(text.contains("HARM_CATEGORY_DANGEROUS_CONTENT (HIGH)"), "{text}");

    // the answer is cut by the safety filter after some text
    for reason in ["SAFETY", "RECITATION", "PROHIBITED_CONTENT", "BLOCKLIST", "SPII"] {
        let mock = Mock::start(vec![Reply::Sse(vec![
            chunk(&json!([{"text": "partial"}])),
            finish(reason, &usage()),
        ])])
        .await;
        let m = gemini(&mock.url, "gemini-2.5-flash");
        let events = collect(provider(&m).as_ref(), request(&m)).await;
        let (msg, retryable) = last(&events);
        assert!(matches!(events.last(), Some(AssistantEvent::Error { .. })), "{reason}");
        assert!(!retryable);
        assert_eq!(msg.stop_reason, StopReason::Error);
        assert_eq!(msg.raw_stop_reason.as_deref(), Some(reason));
        assert!(msg.error_message.as_deref().unwrap().contains(reason));
        assert_eq!(msg.text(), "partial");
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AssistantEvent::Done { .. } | AssistantEvent::Error { .. }))
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn auth_failure_is_not_retried_and_hides_the_key() {
    let mock = Mock::start(vec![Reply::Status(
        401,
        vec![],
        r#"{"error":{"code":401,"message":"API key not valid. Please pass a valid API key.","status":"UNAUTHENTICATED"}}"#
            .into(),
    )])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let (msg, retryable) = last(&events);
    assert!(!retryable);
    assert_eq!(msg.stop_reason, StopReason::Error);
    let text = msg.error_message.as_deref().unwrap();
    assert!(text.starts_with("401 "), "{text}");
    assert!(!text.contains(KEY));
    assert_eq!(mock.seen().len(), 1);
    // 403 likewise
    let mock = Mock::start(vec![Reply::Status(403, vec![], "{}".into())]).await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    assert!(!last(&events).1);
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn rate_limit_is_retried_with_retry_after() {
    let mock = Mock::start(vec![
        Reply::Status(429, vec![("retry-after", "0")], r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED"}}"#.into()),
        Reply::Status(
            503,
            vec![],
            r#"{"error":{"code":503,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"0.001s"}]}}"#
                .into(),
        ),
        Reply::Sse(vec![chunk(&json!([{"text": "after retry"}])), finish("STOP", &usage())]),
    ])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    assert_eq!(last(&events).0.text(), "after retry");
    assert_eq!(mock.seen().len(), 3);
    assert_eq!(events.iter().filter(|e| **e == AssistantEvent::Start).count(), 1);

    // the delay of the body's RetryInfo is the one used: a long one ends the request at once, naming it
    let mock = Mock::start(vec![Reply::Status(
        503,
        vec![],
        r#"{"error":{"code":503,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"3600s"}]}}"#
            .into(),
    )])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let text = last(&events).0.error_message.clone().unwrap_or_default();
    assert!(text.starts_with("Server requested 3600s retry delay"), "{text}");
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn usage_is_mapped_like_pi() {
    let mock = Mock::start(vec![Reply::Sse(vec![
        chunk(&json!([{"text": "x"}])),
        finish("MAX_TOKENS", &usage()),
    ])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Length);
    let u = &msg.usage;
    assert_eq!((u.input, u.output, u.cache_read, u.cache_write), (70, 15, 30, 0));
    assert_eq!((u.reasoning, u.total_tokens), (Some(5), 115));
    let want = (70.0 * 3.0 + 15.0 * 15.0 + 30.0 * 0.3) / 1e6;
    assert!((u.cost.total - want).abs() < 1e-12, "{}", u.cost.total);
}

#[tokio::test]
async fn missing_finish_reason_and_cancel() {
    let mock = Mock::start(vec![Reply::Sse(vec![chunk(&json!([{"text": "cut"}]))])]).await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let (msg, retryable) = last(&events);
    assert!(
        msg.error_message
            .as_deref()
            .unwrap()
            .contains("ended without a finish reason after receiving 1 chunk")
    );
    assert!(retryable);

    let mock = Mock::start(vec![Reply::Hang(vec![chunk(&json!([{"text": "so far"}]))])]).await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let cancel = CancelToken::new();
    let mut rx = provider(&m).stream(request(&m), cancel.clone());
    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        let text = matches!(ev, AssistantEvent::TextDelta { .. });
        events.push(ev);
        if text {
            cancel.cancel();
        }
    }
    let (msg, retryable) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Aborted);
    assert!(!retryable);
    assert!(matches!(
        events.last(),
        Some(AssistantEvent::Error {
            reason: StopReason::Aborted,
            ..
        })
    ));
}

#[tokio::test]
async fn in_stream_error_object_ends_the_stream() {
    let mock = Mock::start(vec![Reply::Sse(vec![data(
        &json!({"error": {"code": 400, "message": "bad things"}}),
    )])])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let (msg, retryable) = last(&events);
    assert_eq!(msg.error_message.as_deref(), Some("bad things"));
    assert!(!retryable);
}

#[tokio::test]
async fn an_in_stream_error_keeps_its_code_so_a_transient_one_is_retried() {
    let mock = Mock::start(vec![
        Reply::Sse(vec![data(
            &json!({"error": {"code": 502, "message": "Provider returned error"}}),
        )]),
        Reply::Sse(vec![chunk(&json!([{"text": "ok"}])), finish("STOP", &usage())]),
    ])
    .await;
    let m = gemini(&mock.url, "gemini-2.5-flash");
    let events = collect(provider(&m).as_ref(), request(&m)).await;
    let (msg, _) = last(&events);
    assert_eq!((msg.stop_reason, msg.text().as_str()), (StopReason::Stop, "ok"));
    assert_eq!(mock.seen().len(), 2, "the 502 in the chunk was retried");
}
