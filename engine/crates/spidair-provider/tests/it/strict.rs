#![expect(clippy::unwrap_used, reason = "test helpers fail the test on errors")]
//! Anthropic strict tools against a scripted server: the strict-limit fallback (Pi's `hasExceededStrictToolLimits`
//! and the send loop's catch), and the request counts it leaves in the cache stats.

use crate::common;

use common::{Mock, Reply, collect, event, last, model};
use serde_json::{Value, json};
use spidair_provider::{Auth, CacheOptions, CacheStats, provider_with_cache};
use spidair_types::{
    ConstrainedSampling, ContentBlock, Secret, StopReason, StreamRequest, StrictMode, ToolCall, ToolDef, UserMessage,
};

const ANTHROPIC: &str = "anthropic-messages";

const LIMIT_BODY: &str =
    r#"{"type":"error","error":{"type":"invalid_request_error","message":"Too many strict tools (21 > 20)"}}"#;

fn key() -> Auth {
    Auth::ApiKey(Secret("test-key".into()))
}

/// A Prefer tool with a plain object schema.
fn prefer_tool(name: &str) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: format!("{name} tool"),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
        constrained_sampling: Some(ConstrainedSampling::JsonSchema {
            strict: StrictMode::Prefer,
        }),
    }
}

/// A request of `session` on a strict-capable model, with `tools`.
fn request(url: &str, session: &str, tools: Vec<ToolDef>) -> StreamRequest {
    let mut m = model(ANTHROPIC, url);
    m.compat = Some(json!({"supportsStrictTools": true}));
    let mut req = StreamRequest::new(m);
    req.session_id = Some(session.into());
    req.tools = tools;
    req.messages = vec![UserMessage::new("hi").into()];
    req
}

fn text_reply(text: &str) -> Reply {
    let chunks = vec![
        event(
            "message_start",
            &json!({"type": "message_start", "message": {"id": "msg_1", "model": "m1", "usage": {"input_tokens": 10}}}),
        ),
        event(
            "content_block_start",
            &json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        ),
        event(
            "content_block_delta",
            &json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
        ),
        event("content_block_stop", &json!({"type": "content_block_stop", "index": 0})),
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}}),
        ),
        event("message_stop", &json!({"type": "message_stop"})),
    ];
    Reply::Sse(chunks)
}

fn limit_reply() -> Reply {
    Reply::Status(400, vec![], LIMIT_BODY.into())
}

/// Per tool of a recorded body: whether it carries a `strict` key.
fn sent_strict(body: &Value) -> Vec<bool> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.get("strict").is_some())
        .collect()
}

fn provider(url: &str, stats: &CacheStats) -> std::sync::Arc<dyn spidair_types::Provider> {
    let options = CacheOptions {
        stats: stats.clone(),
        ..CacheOptions::default()
    };
    provider_with_cache(&model(ANTHROPIC, url), key(), options).unwrap()
}

#[tokio::test]
async fn limit_rejection_is_resent_non_strict_and_the_session_is_remembered() {
    let mock = Mock::start(vec![limit_reply(), text_reply("ok"), text_reply("again")]).await;
    let stats = CacheStats::default();
    let p = provider(&mock.url, &stats);
    let tools = vec![prefer_tool("read"), prefer_tool("bash")];

    // the first request is rejected, then resent once without the strict keys
    let events = collect(p.as_ref(), request(&mock.url, "fallback-s1", tools.clone())).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(msg.text(), "ok");
    let seen = mock.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(sent_strict(&seen[0].body), vec![true, true]);
    assert_eq!(sent_strict(&seen[1].body), vec![false, false]);
    // a rejected request is not counted: the stream is one request
    assert_eq!(stats.totals().requests, 1);

    // a later request of the same session starts non-strict and is not rejected
    let events = collect(p.as_ref(), request(&mock.url, "fallback-s1", tools)).await;
    assert_eq!(last(&events).0.text(), "again");
    let seen = mock.seen();
    assert_eq!(seen.len(), 3);
    assert_eq!(sent_strict(&seen[2].body), vec![false, false]);
    assert_eq!(stats.totals().requests, 2);
}

#[tokio::test]
async fn a_session_without_the_mark_still_sends_strict_tools() {
    let mock = Mock::start(vec![limit_reply(), text_reply("resent"), text_reply("other")]).await;
    let stats = CacheStats::default();
    let p = provider(&mock.url, &stats);
    // one session is rejected, and so marked
    let events = collect(p.as_ref(), request(&mock.url, "fallback-s2", vec![prefer_tool("read")])).await;
    assert_eq!(last(&events).0.text(), "resent");
    // another session is not
    let events = collect(p.as_ref(), request(&mock.url, "fallback-s3", vec![prefer_tool("read")])).await;
    assert_eq!(last(&events).0.text(), "other");
    let seen = mock.seen();
    assert_eq!(seen.len(), 3);
    assert_eq!(sent_strict(&seen[1].body), vec![false]);
    assert_eq!(sent_strict(&seen[2].body), vec![true]);
}

#[tokio::test]
async fn other_400s_are_not_retried() {
    let other = r#"{"type":"error","error":{"type":"invalid_request_error","message":"tools.0: bad schema"}}"#;
    let mock = Mock::start(vec![Reply::Status(400, vec![], other.into())]).await;
    let stats = CacheStats::default();
    let events = collect(
        provider(&mock.url, &stats).as_ref(),
        request(&mock.url, "fallback-s4", vec![prefer_tool("read")]),
    )
    .await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert_eq!(mock.seen().len(), 1);
    assert_eq!(sent_strict(&mock.seen()[0].body), vec![true]);
}

#[tokio::test]
async fn limit_text_with_another_error_type_is_not_retried() {
    let body = r#"{"type":"error","error":{"type":"api_error","message":"Too many strict tools (21 > 20)"}}"#;
    let mock = Mock::start(vec![Reply::Status(400, vec![], body.into())]).await;
    let stats = CacheStats::default();
    let events = collect(
        provider(&mock.url, &stats).as_ref(),
        request(&mock.url, "fallback-s5", vec![prefer_tool("read")]),
    )
    .await;
    assert_eq!(last(&events).0.stop_reason, StopReason::Error);
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn limit_rejection_without_preferred_tools_is_not_retried() {
    // no tools at all: nothing was sent strict
    let mock = Mock::start(vec![limit_reply()]).await;
    let stats = CacheStats::default();
    let events = collect(
        provider(&mock.url, &stats).as_ref(),
        request(&mock.url, "fallback-s6", vec![]),
    )
    .await;
    assert_eq!(last(&events).0.stop_reason, StopReason::Error);
    assert_eq!(mock.seen().len(), 1);

    // a Prefer tool that is not strict (the model does not support strict tools) is not preferred-strict either
    let mut m = model(ANTHROPIC, &mock.url);
    m.compat = None;
    let mut req = StreamRequest::new(m);
    req.session_id = Some("fallback-s7".into());
    req.tools = vec![prefer_tool("read")];
    req.messages = vec![UserMessage::new("hi").into()];
    let mock = Mock::start(vec![limit_reply()]).await;
    req.model.base_url = mock.url.clone();
    let events = collect(provider(&mock.url, &stats).as_ref(), req).await;
    assert_eq!(last(&events).0.stop_reason, StopReason::Error);
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn a_rejected_then_resent_tool_call_round_trip_keeps_the_history() {
    // the rebuilt request carries the same messages (an earlier tool call and its result)
    let mock = Mock::start(vec![limit_reply(), text_reply("done")]).await;
    let stats = CacheStats::default();
    let p = provider(&mock.url, &stats);
    let mut req = request(&mock.url, "fallback-s8", vec![prefer_tool("read")]);
    req.messages = vec![
        UserMessage::new("hi").into(),
        spidair_types::AssistantMessage {
            content: vec![ContentBlock::ToolCall(ToolCall::new(
                "t1",
                "read",
                json!({"path": "a"}),
            ))],
            api: ANTHROPIC.into(),
            provider: "test".into(),
            model: "m1".into(),
            stop_reason: StopReason::ToolUse,
            ..Default::default()
        }
        .into(),
        spidair_types::ToolResultMessage {
            tool_call_id: "t1".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("file")],
            ..Default::default()
        }
        .into(),
    ];
    let events = collect(p.as_ref(), req).await;
    assert_eq!(last(&events).0.text(), "done");
    let seen = mock.seen();
    assert_eq!(seen[0].body["messages"], seen[1].body["messages"]);
    assert_eq!(seen[0].body["messages"][1]["content"][0]["id"], "t1");
}
