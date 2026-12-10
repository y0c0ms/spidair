//! The Code Assist (`google-gemini-cli`, provider `google-antigravity`) and Vertex AI (`google-vertex`) transports
//! against a scripted server.

#![expect(clippy::unwrap_used, reason = "helpers fail the test on errors")]

use crate::common;

use common::{Mock, Reply, collect, data, last, model};
use serde_json::{Value, json};
use spidair_provider::{Auth, BearerToken, provider_for};
use spidair_types::{
    AssistantEvent, ContentBlock, Model, Provider, Secret, StopReason, StreamRequest, ThinkingLevel, ToolCall, ToolDef,
    ToolResultMessage, UserMessage,
};

const CA_TOKEN: &str = "FAKE-CA-TOKEN-0001";
const ADC_TOKEN: &str = "FAKE-ADC-ACCESS-0001";
const PROJECT: &str = "fake-project-1";
const SIG: &str = "c2lnbmF0dXJlLTE=";

fn bearer(secret: &str) -> Auth {
    Auth::Bearer(BearerToken::new(Secret(secret.into())))
}

fn ca_secret() -> String {
    json!({"token": CA_TOKEN, "projectId": PROJECT}).to_string()
}

fn ca_model(url: &str) -> Model {
    Model {
        id: "gemini-3-flash-preview".into(),
        provider: "google-antigravity".into(),
        ..model("google-gemini-cli", url)
    }
}

fn ca(m: &Model) -> std::sync::Arc<dyn Provider> {
    provider_for(m, bearer(&ca_secret())).unwrap()
}

fn request(m: &Model) -> StreamRequest {
    let mut req = StreamRequest::new(m.clone());
    req.messages = vec![UserMessage::new("hi").into()];
    req
}

fn chunk(parts: &Value) -> Value {
    json!({"responseId": "r1", "candidates": [{"content": {"role": "model", "parts": parts}}]})
}

fn finish(reason: &str) -> Value {
    json!({"candidates": [{"finishReason": reason}], "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 5, "totalTokenCount": 15}})
}

/// Code Assist chunks are wrapped in `{response}`.
fn wrapped(chunks: &[Value]) -> Reply {
    Reply::Sse(chunks.iter().map(|c| data(&json!({"response": c}))).collect())
}

/// Vertex chunks come as they are.
fn plain(chunks: &[Value]) -> Reply {
    Reply::Sse(chunks.iter().map(data).collect())
}

fn tool_def() -> ToolDef {
    ToolDef {
        name: "read".into(),
        description: "reads".into(),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        constrained_sampling: None,
    }
}

/// Runs a tool call turn and its result turn; returns the second request's contents.
async fn tool_round_trip(p: &dyn Provider, m: &Model, mock: &Mock) -> Value {
    let mut req = request(m);
    req.tools = vec![tool_def()];
    let events = collect(p, req.clone()).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    let call: &ToolCall = msg.tool_calls().next().unwrap();
    assert_eq!(call.arguments, json!({"path": "a.txt"}));
    assert_eq!(call.thought_signature.as_deref(), Some(SIG));
    req.messages.push(msg.clone().into());
    req.messages.push(
        ToolResultMessage {
            tool_call_id: call.id.clone(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("file body")],
            ..ToolResultMessage::default()
        }
        .into(),
    );
    let events = collect(p, req).await;
    assert_eq!(last(&events).0.text(), "done");
    let seen = mock.seen();
    let inner = seen[1].body.get("request").unwrap_or(&seen[1].body);
    inner["contents"].clone()
}

fn no_token(events: &[AssistantEvent], mock: &Mock, tokens: &[&str]) {
    let text = serde_json::to_string(events).unwrap();
    for t in tokens {
        assert!(!text.contains(t), "token in events");
        for s in mock.seen() {
            assert!(!s.path.contains(t));
        }
    }
}

#[tokio::test]
async fn code_assist_text_wraps_the_body_and_unwraps_the_chunks() {
    let mock = Mock::start(vec![wrapped(&[
        chunk(&json!([{"text": "Hi, "}])),
        chunk(&json!([{"text": "there"}])),
        finish("STOP"),
    ])])
    .await;
    let m = ca_model(&mock.url);
    let mut req = request(&m);
    req.system_prompt = "be brief".into();
    req.max_tokens = Some(99);
    let events = collect(ca(&m).as_ref(), req).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.text(), "Hi, there");
    assert_eq!(msg.stop_reason, StopReason::Stop);
    let seen = &mock.seen()[0];
    assert_eq!(seen.path, "/v1internal:streamGenerateContent?alt=sse");
    assert_eq!(seen.body["model"], "gemini-3-flash-preview");
    assert_eq!(seen.body["project"], PROJECT);
    assert_eq!(seen.body["requestType"], "agent");
    assert_eq!(seen.body["userAgent"], "antigravity");
    assert!(seen.body["requestId"].as_str().unwrap().starts_with("agent-"));
    let inner = &seen.body["request"];
    assert_eq!(inner["contents"], json!([{"role": "user", "parts": [{"text": "hi"}]}]));
    assert_eq!(inner["systemInstruction"], json!({"parts": [{"text": "be brief"}]}));
    // not a Claude model: no maxOutputTokens
    assert!(inner["generationConfig"].get("maxOutputTokens").is_none());
    no_token(&events, &mock, &[CA_TOKEN]);
}

#[tokio::test]
async fn code_assist_sends_antigravity_headers() {
    let mock = Mock::start(vec![wrapped(&[chunk(&json!([{"text": "x"}])), finish("STOP")])]).await;
    let m = ca_model(&mock.url);
    collect(ca(&m).as_ref(), request(&m)).await;
    let seen = &mock.seen()[0];
    assert_eq!(seen.headers["authorization"], format!("Bearer {CA_TOKEN}"));
    let ua = &seen.headers["user-agent"];
    assert!(ua.starts_with("antigravity/") && ua.contains('/'), "{ua}");
    assert_eq!(seen.headers["accept"], "text/event-stream");
    // the project is not part of the token
    assert!(!seen.headers["authorization"].contains(PROJECT));
}

#[tokio::test]
async fn code_assist_thinking_signature_is_sent_back() {
    let mock = Mock::start(vec![
        wrapped(&[
            chunk(&json!([{"text": "pondering", "thought": true, "thoughtSignature": SIG}])),
            chunk(&json!([{"text": "answer"}])),
            finish("STOP"),
        ]),
        wrapped(&[chunk(&json!([{"text": "ok"}])), finish("STOP")]),
    ])
    .await;
    let m = ca_model(&mock.url);
    let p = ca(&m);
    let mut req = request(&m);
    req.thinking = ThinkingLevel::High;
    let events = collect(p.as_ref(), req.clone()).await;
    assert!(events.contains(&AssistantEvent::ThinkingDelta {
        content_index: 0,
        delta: "pondering".into()
    }));
    let (msg, _) = last(&events);
    assert_eq!(msg.text(), "answer");
    assert_eq!(
        mock.seen()[0].body["request"]["generationConfig"]["thinkingConfig"],
        json!({"includeThoughts": true, "thinkingLevel": "HIGH"})
    );
    req.messages.push(msg.clone().into());
    req.messages.push(UserMessage::new("again").into());
    collect(p.as_ref(), req).await;
    assert_eq!(
        mock.seen()[1].body["request"]["contents"][1]["parts"][0],
        json!({"thought": true, "text": "pondering", "thoughtSignature": SIG})
    );
}

#[tokio::test]
async fn code_assist_tool_round_trip_carries_the_signature() {
    let mock = Mock::start(vec![
        wrapped(&[
            chunk(&json!([{"functionCall": {"name": "read", "args": {"path": "a.txt"}}, "thoughtSignature": SIG}])),
            finish("STOP"),
        ]),
        wrapped(&[chunk(&json!([{"text": "done"}])), finish("STOP")]),
    ])
    .await;
    let m = ca_model(&mock.url);
    let contents = tool_round_trip(ca(&m).as_ref(), &m, &mock).await;
    assert_eq!(contents[1]["parts"][0]["thoughtSignature"], SIG);
    assert_eq!(contents[1]["parts"][0]["functionCall"]["name"], "read");
    assert_eq!(
        contents[2]["parts"][0]["functionResponse"]["response"],
        json!({"output": "file body"})
    );
    assert_eq!(mock.seen()[1].body["project"], PROJECT);
}

#[tokio::test]
async fn code_assist_safety_block_is_an_error() {
    let mock = Mock::start(vec![wrapped(&[chunk(&json!([{"text": "partial"}])), finish("SAFETY")])]).await;
    let m = ca_model(&mock.url);
    let events = collect(ca(&m).as_ref(), request(&m)).await;
    let (msg, retryable) = last(&events);
    assert!(matches!(events.last(), Some(AssistantEvent::Error { .. })));
    assert!(!retryable);
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert!(msg.error_message.as_deref().unwrap().contains("SAFETY"));
    assert_eq!(msg.text(), "partial");

    let blocked = json!({"promptFeedback": {"blockReason": "PROHIBITED_CONTENT"}});
    let mock = Mock::start(vec![wrapped(&[blocked])]).await;
    let m = ca_model(&mock.url);
    let events = collect(ca(&m).as_ref(), request(&m)).await;
    let text = last(&events).0.error_message.clone().unwrap();
    assert!(text.contains("prompt blocked: PROHIBITED_CONTENT"), "{text}");
}

#[tokio::test]
async fn code_assist_401_is_not_retried_and_hides_the_token() {
    let mock = Mock::start(vec![Reply::Status(
        401,
        vec![],
        r#"{"error":{"code":401,"message":"Request had invalid authentication credentials.","status":"UNAUTHENTICATED"}}"#
            .into(),
    )])
    .await;
    let m = ca_model(&mock.url);
    let events = collect(ca(&m).as_ref(), request(&m)).await;
    let (msg, retryable) = last(&events);
    assert!(!retryable);
    assert_eq!(msg.stop_reason, StopReason::Error);
    let text = msg.error_message.as_deref().unwrap();
    assert!(text.contains("access token was rejected"), "{text}");
    assert!(text.contains("/login google-antigravity"), "{text}");
    no_token(&events, &mock, &[CA_TOKEN]);
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn code_assist_429_is_retried() {
    let mock = Mock::start(vec![
        Reply::Status(
            429,
            vec![("retry-after", "0")],
            r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED"}}"#.into(),
        ),
        wrapped(&[chunk(&json!([{"text": "after retry"}])), finish("STOP")]),
    ])
    .await;
    let m = ca_model(&mock.url);
    let events = collect(ca(&m).as_ref(), request(&m)).await;
    assert_eq!(last(&events).0.text(), "after retry");
    assert_eq!(mock.seen().len(), 2);
    assert_eq!(events.iter().filter(|e| **e == AssistantEvent::Start).count(), 1);
}

#[tokio::test]
async fn code_assist_bare_token_asks_to_sign_in_again() {
    let mock = Mock::start(vec![]).await;
    let m = ca_model(&mock.url);
    for secret in [CA_TOKEN.to_owned(), json!({"token": CA_TOKEN}).to_string()] {
        let p = provider_for(&m, bearer(&secret)).unwrap();
        let events = collect(p.as_ref(), request(&m)).await;
        let (msg, retryable) = last(&events);
        assert!(!retryable);
        let text = msg.error_message.as_deref().unwrap();
        assert!(text.contains("sign in again: /login google-antigravity"), "{text}");
        no_token(&events, &mock, &[CA_TOKEN]);
    }
    assert!(mock.seen().is_empty());
}

fn vertex_model(url: &str, location: &str) -> Model {
    Model {
        id: "gemini-3-flash-preview".into(),
        provider: "google-vertex".into(),
        base_url: format!("{url}/v1/projects/{PROJECT}/locations/{location}/publishers/google"),
        ..model("google-vertex", url)
    }
}

fn vertex(m: &Model) -> std::sync::Arc<dyn Provider> {
    provider_for(m, bearer(ADC_TOKEN)).unwrap()
}

#[tokio::test]
async fn vertex_url_comes_from_project_and_location() {
    for location in ["europe-west4", "global"] {
        let mock = Mock::start(vec![plain(&[chunk(&json!([{"text": "Hi"}])), finish("STOP")])]).await;
        let m = vertex_model(&mock.url, location);
        let events = collect(vertex(&m).as_ref(), request(&m)).await;
        assert_eq!(last(&events).0.text(), "Hi");
        let seen = &mock.seen()[0];
        assert_eq!(
            seen.path,
            format!(
                "/v1/projects/{PROJECT}/locations/{location}/publishers/google/models/gemini-3-flash-preview:streamGenerateContent?alt=sse"
            )
        );
        assert_eq!(seen.headers["authorization"], format!("Bearer {ADC_TOKEN}"));
        assert!(!seen.headers.contains_key("x-goog-api-key"));
        // the body is the plain Gemini body
        assert_eq!(
            seen.body["contents"],
            json!([{"role": "user", "parts": [{"text": "hi"}]}])
        );
        no_token(&events, &mock, &[ADC_TOKEN]);
    }
}

#[tokio::test]
async fn vertex_tool_round_trip() {
    let mock = Mock::start(vec![
        plain(&[
            chunk(&json!([{"functionCall": {"name": "read", "args": {"path": "a.txt"}}, "thoughtSignature": SIG}])),
            finish("STOP"),
        ]),
        plain(&[chunk(&json!([{"text": "done"}])), finish("STOP")]),
    ])
    .await;
    let m = vertex_model(&mock.url, "us-central1");
    let contents = tool_round_trip(vertex(&m).as_ref(), &m, &mock).await;
    assert_eq!(contents[1]["parts"][0]["thoughtSignature"], SIG);
    assert_eq!(contents[2]["parts"][0]["functionResponse"]["name"], "read");
}

#[tokio::test]
async fn vertex_401_is_not_retried_and_hides_the_token() {
    let mock = Mock::start(vec![Reply::Status(401, vec![], r#"{"error":{"code":401}}"#.into())]).await;
    let m = vertex_model(&mock.url, "global");
    let events = collect(vertex(&m).as_ref(), request(&m)).await;
    let (msg, retryable) = last(&events);
    assert!(!retryable);
    let text = msg.error_message.as_deref().unwrap();
    assert!(text.contains("access token was rejected"), "{text}");
    no_token(&events, &mock, &[ADC_TOKEN]);
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn vertex_429_is_retried() {
    let mock = Mock::start(vec![
        Reply::Status(429, vec![("retry-after", "0")], r#"{"error":{"code":429}}"#.into()),
        plain(&[chunk(&json!([{"text": "after retry"}])), finish("STOP")]),
    ])
    .await;
    let m = vertex_model(&mock.url, "global");
    let events = collect(vertex(&m).as_ref(), request(&m)).await;
    assert_eq!(last(&events).0.text(), "after retry");
    assert_eq!(mock.seen().len(), 2);
}
