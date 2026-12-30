//! The next request after an import: every tool call is answered by a result in the turn after it, no result is
//! orphaned, and no thinking, signature or thought part is sent — for Anthropic, `OpenAI` and Gemini. The conversation is
//! the Claude Code transcript `spidair-sesync` converts; the bodies come from the scripted server.

#![expect(
    clippy::expect_used,
    reason = "a test fails on a conversion or a request that is not there"
)]

use crate::common::{Mock, Reply, collect, model};
use serde_json::{Value, json};
use spidair_provider::{Auth, provider_for};
use spidair_types::{
    AssistantMessage, ContentBlock, Message, Model, Secret, StopReason, StreamRequest, ThinkingContent, ToolCall,
    ToolDef, ToolResultMessage, UserMessage,
};

/// The Claude Code transcript that the sesync tests convert.
const CLAUDE_TOOLS: &str = include_str!("../../../spidair-sesync/tests/fixtures/claude-tools.jsonl");
/// Text the imported thinking carries: none of it may reach a request.
const REASONING: [&str; 3] = ["fixture reasoning", "fixture-signature-1", "fixture-redacted-1"];
/// A tool result's text in the fixture: it is sent.
const RESULT_TEXT: &str = "test result: ok. 3 passed";

/// The converted conversation as spidair reads its messages.
fn imported() -> Vec<Message> {
    let body = spidair_sesync::convert::convert("claude", CLAUDE_TOOLS)
        .expect("converted")
        .body;
    body.lines()
        .skip(1)
        .map(|l| serde_json::from_str::<Value>(l).expect("an entry"))
        .filter(|e| e["type"] == "message")
        .map(|e| serde_json::from_value(e["message"].clone()).expect("a spidair message"))
        .collect()
}

/// The conversation of the prompt after the import: the converted messages, then a new user turn.
fn next_messages() -> Vec<Message> {
    let mut messages = imported();
    messages.push(UserMessage::new("continue").into());
    messages
}

/// A request of `messages`, with the tools the transcript uses.
fn request_of(model: Model, messages: Vec<Message>) -> StreamRequest {
    let mut req = StreamRequest::new(model);
    req.messages = messages;
    req.tools = ["read", "bash", "edit", "web_search"]
        .into_iter()
        .map(|name| ToolDef {
            name: name.into(),
            description: name.into(),
            parameters: json!({"type": "object"}),
            ..Default::default()
        })
        .collect();
    req
}

/// The body the provider sends for a request of `messages`, as the scripted server recorded it.
async fn sent_body(mut model: Model, messages: Vec<Message>) -> Value {
    let mock = Mock::start(vec![Reply::Status(400, vec![], "{}".into())]).await;
    model.base_url = mock.url.clone();
    let provider = provider_for(&model, Auth::ApiKey(Secret("test-key".into()))).expect("a provider");
    collect(provider.as_ref(), request_of(model, messages)).await;
    mock.seen().first().expect("one request").body.clone()
}

/// The blocks of a message's `content`, when it is an array.
fn blocks(message: &Value) -> Vec<Value> {
    message["content"].as_array().cloned().unwrap_or_default()
}

/// Anthropic: each `tool_use` is answered by a `tool_result` in the very next user message, and each `tool_result`
/// answers a `tool_use` of the assistant message before it. Returns how many calls were sent.
fn assert_anthropic_pairs(messages: &[Value]) -> usize {
    let mut open: Vec<String> = Vec::new();
    let mut sent = 0;
    for m in messages {
        match m["role"].as_str() {
            Some("assistant") => {
                assert!(
                    open.is_empty(),
                    "a call is unanswered before an assistant turn: {open:?}"
                );
                open = blocks(m)
                    .iter()
                    .filter(|b| b["type"] == "tool_use")
                    .filter_map(|b| b["id"].as_str().map(str::to_owned))
                    .collect();
                sent += open.len();
            }
            Some("user") => {
                for b in blocks(m).iter().filter(|b| b["type"] == "tool_result") {
                    let id = b["tool_use_id"].as_str().unwrap_or_default();
                    assert!(open.iter().any(|o| o == id), "orphaned tool_result {id}: open {open:?}");
                    open.retain(|o| o != id);
                }
                assert!(
                    open.is_empty(),
                    "calls without a result in the next user message: {open:?}"
                );
            }
            other => panic!("unexpected role {other:?}"),
        }
    }
    assert!(open.is_empty(), "calls left open at the end: {open:?}");
    sent
}

/// `OpenAI` chat completions: each `tool` message answers a call of the assistant message before it, and every call is
/// answered before the next turn. Returns how many calls were sent.
fn assert_openai_pairs(messages: &[Value]) -> usize {
    let mut open: Vec<String> = Vec::new();
    let mut sent = 0;
    for m in messages {
        match m["role"].as_str() {
            Some("assistant") => {
                assert!(
                    open.is_empty(),
                    "a call is unanswered before an assistant turn: {open:?}"
                );
                open = m["tool_calls"].as_array().map_or_else(Vec::new, |calls| {
                    calls
                        .iter()
                        .filter_map(|c| c["id"].as_str().map(str::to_owned))
                        .collect()
                });
                sent += open.len();
            }
            Some("tool") => {
                let id = m["tool_call_id"].as_str().unwrap_or_default();
                assert!(
                    open.iter().any(|o| o == id),
                    "orphaned tool message {id}: open {open:?}"
                );
                open.retain(|o| o != id);
            }
            other => assert!(open.is_empty(), "calls unanswered before {other:?}: {open:?}"),
        }
    }
    assert!(open.is_empty(), "calls left open at the end: {open:?}");
    sent
}

/// Gemini: a turn's `functionCall` parts are answered, by name and in order, by the `functionResponse` parts of the
/// next turn. Returns how many calls were sent.
fn assert_gemini_pairs(contents: &[Value]) -> usize {
    let mut open: Vec<String> = Vec::new();
    let mut sent = 0;
    for c in contents {
        let parts = c["parts"].as_array().cloned().unwrap_or_default();
        if c["role"] == "model" {
            assert!(open.is_empty(), "calls unanswered before a model turn: {open:?}");
            open = parts
                .iter()
                .filter_map(|p| p["functionCall"]["name"].as_str().map(str::to_owned))
                .collect();
            sent += open.len();
        } else {
            let answered: Vec<String> = parts
                .iter()
                .filter_map(|p| p["functionResponse"]["name"].as_str().map(str::to_owned))
                .collect();
            assert_eq!(
                answered, open,
                "the responses answer the calls of the turn before, in order"
            );
            open.clear();
        }
    }
    sent
}

/// Nothing of the imported thinking, its signatures, or a thought part reaches the request; the results' text does.
fn assert_no_reasoning(body: &Value) {
    let text = body.to_string();
    for needle in REASONING {
        assert!(!text.contains(needle), "{needle} is in the request");
    }
    for key in [
        "thinkingSignature",
        "thoughtSignature",
        "\"thought\":true",
        "\"redacted_thinking\"",
    ] {
        assert!(!text.contains(key), "{key} is in the request");
    }
    assert!(text.contains(RESULT_TEXT), "a tool result's text is not in the request");
}

#[tokio::test]
async fn an_anthropic_request_after_a_claude_import_pairs_every_call_and_sends_no_thinking() {
    let mut m = model("anthropic-messages", "");
    // The transcript's own provider, API and model id: only the import marker keeps its thinking out.
    m.provider = "anthropic".into();
    m.id = "claude-sonnet-5-5".into();
    let body = sent_body(m, next_messages()).await;
    let messages = body["messages"].as_array().expect("messages");
    assert_eq!(
        assert_anthropic_pairs(messages),
        4,
        "the four calls of the transcript are sent"
    );
    assert_no_reasoning(&body);
}

#[tokio::test]
async fn an_openai_request_after_a_claude_import_pairs_every_call_and_sends_no_reasoning() {
    let body = sent_body(model("openai-completions", ""), next_messages()).await;
    let messages = body["messages"].as_array().expect("messages");
    assert_eq!(
        assert_openai_pairs(messages),
        4,
        "the four calls of the transcript are sent"
    );
    assert_no_reasoning(&body);
}

#[tokio::test]
async fn a_gemini_request_after_a_claude_import_pairs_every_call_and_sends_no_thought_parts() {
    let body = sent_body(model("google-generative-ai", ""), next_messages()).await;
    let contents = body["contents"].as_array().expect("contents");
    assert_eq!(
        assert_gemini_pairs(contents),
        4,
        "the four calls of the transcript are sent"
    );
    assert_no_reasoning(&body);
}

#[tokio::test]
async fn a_native_same_model_message_still_replays_its_signed_thinking() {
    // Guard for the other side of the rule: a message spidair wrote itself, for the model it names, keeps its thinking.
    let mock = Mock::start(vec![Reply::Status(400, vec![], "{}".into())]).await;
    let mut m = model("anthropic-messages", "");
    m.provider = "anthropic".into();
    m.id = "claude-sonnet-5-5".into();
    m.base_url = mock.url.clone();
    let mut req = StreamRequest::new(m.clone());
    req.tools = vec![ToolDef {
        name: "read".into(),
        description: "read".into(),
        parameters: json!({"type": "object"}),
        ..Default::default()
    }];
    req.messages = vec![
        UserMessage::new("read it").into(),
        Message::Assistant(AssistantMessage {
            content: vec![
                ContentBlock::Thinking(ThinkingContent {
                    thinking: "native reasoning".into(),
                    thinking_signature: Some("native-sig".into()),
                    redacted: None,
                }),
                ContentBlock::ToolCall(ToolCall::new("toolu_native", "read", json!({"path": "a"}))),
            ],
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        }),
        Message::ToolResult(ToolResultMessage {
            tool_call_id: "toolu_native".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("ok")],
            ..ToolResultMessage::default()
        }),
    ];
    let provider = provider_for(&m, Auth::ApiKey(Secret("test-key".into()))).expect("a provider");
    collect(provider.as_ref(), req).await;
    let body = mock.seen().first().expect("one request").body.clone();
    assert!(
        body.to_string().contains("native-sig"),
        "the signed thinking is replayed: {body}"
    );
}

/// Conversations where a tool result has no call before it, or a call's result comes after a message that closed the call
/// (the transform pairs it with its placeholder), or the call's batch has a result with no call in it: each must still
/// send a request every provider accepts.
fn orphan_result_conversations() -> Vec<Vec<Message>> {
    let call = |ids: &[&str]| -> Message {
        AssistantMessage {
            content: ids
                .iter()
                .map(|id| ContentBlock::ToolCall(ToolCall::new(*id, "read", json!({"path": "a"}))))
                .collect(),
            api: "other-api".into(),
            provider: "other".into(),
            model: "other".into(),
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        }
        .into()
    };
    let answer = |id: &str| -> Message {
        Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text(RESULT_TEXT)],
            ..ToolResultMessage::default()
        })
    };
    vec![
        vec![answer("toolu_orphan"), UserMessage::new("next").into()],
        vec![
            call(&["toolu_orphan"]),
            UserMessage::new("between").into(),
            answer("toolu_orphan"),
            UserMessage::new("next").into(),
        ],
        vec![
            call(&["toolu_a", "toolu_b"]),
            answer("toolu_a"),
            answer("toolu_orphan"),
            answer("toolu_b"),
            UserMessage::new("next").into(),
        ],
    ]
}

#[tokio::test]
async fn the_orphan_results_keep_every_request_valid_on_anthropic() {
    for messages in orphan_result_conversations() {
        let body = sent_body(model("anthropic-messages", ""), messages).await;
        assert_anthropic_pairs(body["messages"].as_array().expect("messages"));
        assert!(
            body.to_string().contains(RESULT_TEXT),
            "the orphan's text is sent: {body}"
        );
    }
}

#[tokio::test]
async fn the_orphan_results_keep_every_request_valid_on_openai() {
    for messages in orphan_result_conversations() {
        let body = sent_body(model("openai-completions", ""), messages).await;
        assert_openai_pairs(body["messages"].as_array().expect("messages"));
        assert!(
            body.to_string().contains(RESULT_TEXT),
            "the orphan's text is sent: {body}"
        );
    }
}

#[tokio::test]
async fn the_orphan_results_keep_every_request_valid_on_gemini() {
    for messages in orphan_result_conversations() {
        let body = sent_body(model("google-generative-ai", ""), messages).await;
        assert_gemini_pairs(body["contents"].as_array().expect("contents"));
        assert!(
            body.to_string().contains(RESULT_TEXT),
            "the orphan's text is sent: {body}"
        );
    }
}
