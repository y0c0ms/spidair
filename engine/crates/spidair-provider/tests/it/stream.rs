//! Providers against a scripted HTTP server replaying recorded-style SSE streams.

use crate::common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Mock, Reply, collect, data, event, last, model};
use serde_json::{Value, json};
use spidair_provider::{Auth, MAX_RETRIES, provider_for};
use spidair_types::{
    AssistantEvent, AssistantMessage, CancelToken, ContentBlock, Refusal, Secret, StopReason, StreamRequest,
    ThinkingContent, ThinkingLevel, ToolCall, ToolDef, ToolResultMessage, UserMessage,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ANTHROPIC: &str = "anthropic-messages";
const OPENAI: &str = "openai-completions";

fn key() -> Auth {
    Auth::ApiKey(Secret("test-key".into()))
}

fn request(api: &str, url: &str) -> StreamRequest {
    let mut req = StreamRequest::new(model(api, url));
    req.messages = vec![UserMessage::new("hi").into()];
    req
}

fn message_start(usage: &Value) -> String {
    event(
        "message_start",
        &json!({"type": "message_start", "message": {"id": "msg_1", "model": "m1", "usage": usage}}),
    )
}

fn block_start(index: u64, block: &Value) -> String {
    event(
        "content_block_start",
        &json!({"type": "content_block_start", "index": index, "content_block": block}),
    )
}

fn block_delta(index: u64, delta: &Value) -> String {
    event(
        "content_block_delta",
        &json!({"type": "content_block_delta", "index": index, "delta": delta}),
    )
}

fn block_stop(index: u64) -> String {
    event(
        "content_block_stop",
        &json!({"type": "content_block_stop", "index": index}),
    )
}

fn message_end(reason: &str, output: u64) -> Vec<String> {
    vec![
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": output}}),
        ),
        event("message_stop", &json!({"type": "message_stop"})),
    ]
}

fn text_stream(text: &str) -> Vec<String> {
    let mut s = vec![
        message_start(&json!({"input_tokens": 10, "output_tokens": 1})),
        block_start(0, &json!({"type": "text", "text": ""})),
        block_delta(0, &json!({"type": "text_delta", "text": text})),
        block_stop(0),
    ];
    s.extend(message_end("end_turn", 5));
    s
}

#[tokio::test]
async fn anthropic_text_and_cache_usage() {
    let mut chunks = vec![
        message_start(&json!({
            "input_tokens": 100, "output_tokens": 1, "cache_read_input_tokens": 2000,
            "cache_creation_input_tokens": 500, "cache_creation": {"ephemeral_1h_input_tokens": 500}
        })),
        ": ping\n\n".to_owned(),
        event("ping", &json!({"type": "ping"})),
        block_start(0, &json!({"type": "text", "text": "Good"})),
        block_delta(0, &json!({"type": "text_delta", "text": " day"})),
        block_stop(0),
    ];
    chunks.extend(message_end("end_turn", 20));
    let mock = Mock::start(vec![Reply::Sse(chunks)]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    assert_eq!(events[0], AssistantEvent::Start);
    assert!(events.contains(&AssistantEvent::TextDelta {
        content_index: 0,
        delta: " day".into()
    }));
    let (msg, _) = last(&events);
    assert_eq!(msg.text(), "Good day");
    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(msg.raw_stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(msg.response_id.as_deref(), Some("msg_1"));
    let u = &msg.usage;
    assert_eq!((u.input, u.output, u.cache_read, u.cache_write), (100, 20, 2000, 500));
    assert_eq!((u.cache_write_1h, u.total_tokens), (Some(500), 2620));
    let want = (100.0 * 3.0 + 20.0 * 15.0 + 2000.0 * 0.3 + 500.0 * 6.0) / 1e6;
    assert!((u.cost.total - want).abs() < 1e-12, "{}", u.cost.total);
    let seen = &mock.seen()[0];
    assert_eq!(seen.path, "/v1/messages");
    assert_eq!(seen.headers["x-api-key"], "test-key");
    assert_eq!(seen.headers["anthropic-version"], "2023-06-01");
    assert_eq!(seen.body["stream"], true);
}

/// The bench's reply as the app's loop guard cut it on 2026-12-14: its first 100 deltas, then the three events the bench
/// sends to close a reply (tests/fixtures/bench-anthropic-stream.sse). The engine's parser and the Anthropic driver deliver
/// every event of it; a stream that stops at a delta is closed by the app, not by the wire format.
#[tokio::test]
async fn a_bench_reply_of_a_hundred_deltas_streams_to_its_end() {
    let events: Vec<String> = include_str!("../fixtures/bench-anthropic-stream.sse")
        .split_inclusive("\n\n")
        .map(str::to_owned)
        .collect();
    let mock = Mock::start(vec![Reply::Sse(events)]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let deltas = events
        .iter()
        .filter(|e| matches!(e, AssistantEvent::TextDelta { .. }))
        .count();
    assert_eq!(deltas, 100);
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Stop, "{:?}", msg.error_message);
    assert_eq!(msg.text().len(), 100 * 32);
    assert!(msg.text().starts_with("## Section 0"));
}

#[tokio::test]
async fn anthropic_thinking_signature_and_split_tool_json() {
    let mut chunks = vec![
        message_start(&json!({"input_tokens": 5})),
        block_start(0, &json!({"type": "thinking", "thinking": ""})),
        block_delta(0, &json!({"type": "thinking_delta", "thinking": "Need the file."})),
        block_delta(0, &json!({"type": "signature_delta", "signature": "EqQB"})),
        block_delta(0, &json!({"type": "signature_delta", "signature": "sig=="})),
        block_stop(0),
        block_start(1, &json!({"type": "redacted_thinking", "data": "opaque"})),
        block_stop(1),
        block_start(
            2,
            &json!({"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}),
        ),
        block_delta(2, &json!({"type": "input_json_delta", "partial_json": "{\"pa"})),
        block_delta(2, &json!({"type": "input_json_delta", "partial_json": "th\": \"src/a"})),
        block_delta(2, &json!({"type": "input_json_delta", "partial_json": ".rs\"}"})),
        block_stop(2),
    ];
    chunks.extend(message_end("tool_use", 30));
    // split the byte stream in the middle of events and lines
    let joined = chunks.concat();
    let pieces: Vec<String> = joined
        .as_bytes()
        .chunks(37)
        .map(|c| String::from_utf8(c.to_vec()).unwrap())
        .collect();
    let mock = Mock::start(vec![Reply::Sse(pieces)]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    assert_eq!(
        msg.content[0],
        ContentBlock::Thinking(ThinkingContent {
            thinking: "Need the file.".into(),
            thinking_signature: Some("EqQBsig==".into()),
            redacted: None,
        })
    );
    assert_eq!(
        msg.content[1],
        ContentBlock::Thinking(ThinkingContent {
            thinking: "[Reasoning redacted]".into(),
            thinking_signature: Some("opaque".into()),
            redacted: Some(true),
        })
    );
    let call = msg.tool_calls().next().unwrap();
    assert_eq!((call.id.as_str(), call.name.as_str()), ("toolu_1", "read"));
    assert_eq!(call.arguments, json!({"path": "src/a.rs"}));
    let deltas = events
        .iter()
        .filter(|e| matches!(e, AssistantEvent::ToolCallDelta { .. }))
        .count();
    assert_eq!(deltas, 3);
}

#[tokio::test]
async fn anthropic_request_body() {
    let mock = Mock::start(vec![Reply::Sse(text_stream("ok"))]).await;
    let mut req = request(ANTHROPIC, &mock.url);
    req.system_prompt = "You are terse.".into();
    req.thinking = ThinkingLevel::Low;
    req.session_id = Some("sess".into());
    req.tools = vec![
        ToolDef {
            name: "read".into(),
            description: "Read a file".into(),
            parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
            ..Default::default()
        },
        ToolDef {
            name: "bash".into(),
            description: "Run".into(),
            parameters: json!({"type": "object", "properties": {"cmd": {"type": "string"}}}),
            ..Default::default()
        },
    ];
    let prior = AssistantMessage {
        content: vec![
            ContentBlock::Thinking(ThinkingContent {
                thinking: "look".into(),
                thinking_signature: Some("sig1".into()),
                redacted: None,
            }),
            ContentBlock::ToolCall(ToolCall::new("toolu_9", "read", json!({"path": "a.png"}))),
        ],
        api: ANTHROPIC.into(),
        provider: "test".into(),
        model: "m1".into(),
        stop_reason: StopReason::ToolUse,
        ..AssistantMessage::default()
    };
    req.messages = vec![
        UserMessage::new(vec![
            ContentBlock::text("what is this?"),
            ContentBlock::image("iVBO", "image/png"),
        ])
        .into(),
        prior.into(),
        ToolResultMessage {
            tool_call_id: "toolu_9".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("an image"), ContentBlock::image("R0lG", "image/gif")],
            ..ToolResultMessage::default()
        }
        .into(),
    ];
    let provider = provider_for(&req.model, key()).unwrap();
    let events = collect(provider.as_ref(), req).await;
    assert_eq!(last(&events).0.text(), "ok");
    let seen = &mock.seen()[0];
    let b = &seen.body;
    assert_eq!(b["system"][0]["text"], "You are terse.");
    assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
    assert!(b["tools"][0].get("cache_control").is_none());
    assert_eq!(b["tools"][1]["cache_control"]["type"], "ephemeral");
    assert_eq!(b["tools"][0]["input_schema"]["required"], json!(["path"]));
    assert_eq!(b["tools"][1]["input_schema"]["required"], json!([]));
    assert_eq!(b["tools"][0]["eager_input_streaming"], true);
    assert_eq!(b["thinking"]["type"], "enabled");
    assert_eq!(b["thinking"]["budget_tokens"], 2048);
    assert_eq!(b["max_tokens"], 32_000);
    assert_eq!(seen.headers["anthropic-beta"], "interleaved-thinking-2025-05-14");
    let m = b["messages"].as_array().unwrap();
    assert_eq!(
        m[0]["content"][1]["source"],
        json!({"type": "base64", "media_type": "image/png", "data": "iVBO"})
    );
    assert!(m[0]["content"][1].get("cache_control").is_none());
    assert_eq!(
        m[1]["content"][0],
        json!({"type": "thinking", "thinking": "look", "signature": "sig1"})
    );
    assert_eq!(m[1]["content"][1]["input"], json!({"path": "a.png"}));
    let result = &m[2]["content"][0];
    assert_eq!(result["tool_use_id"], "toolu_9");
    assert_eq!(result["content"][1]["type"], "image");
    assert_eq!(result["cache_control"]["type"], "ephemeral");
}

#[tokio::test]
async fn retries_429_with_retry_after_then_succeeds() {
    let mock = Mock::start(vec![
        Reply::Status(
            429,
            vec![("retry-after", "1")],
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#.into(),
        ),
        Reply::Status(529, vec![("retry-after-ms", "1500")], "overloaded".into()),
        Reply::Sse(text_stream("after retry")),
    ])
    .await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let started = std::time::Instant::now();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    // The server's delays are 1 s and 1.5 s. The client's own backoff is at most 0.5 s and 1 s, so a run that ignored
    // either header ends in 2 s or less.
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(2500), "{waited:?}");
    assert_eq!(last(&events).0.text(), "after retry");
    assert_eq!(mock.seen().len(), 3);
    assert_eq!(events.iter().filter(|e| **e == AssistantEvent::Start).count(), 1);
}

#[tokio::test]
async fn gives_up_after_max_retries_and_on_client_errors() {
    let busy = || Reply::Status(503, vec![("retry-after-ms", "1")], String::new());
    let mock = Mock::start((0..=MAX_RETRIES).map(|_| busy()).collect()).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, retryable) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert_eq!(msg.error_message.as_deref(), Some("503 status code (no body)"));
    assert!(retryable);
    assert_eq!(mock.seen().len(), MAX_RETRIES as usize + 1);

    let mock = Mock::start(vec![Reply::Status(
        400,
        vec![],
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 300000 tokens > 200000 maximum"}}"#.into(),
    )])
    .await;
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, retryable) = last(&events);
    assert!(!retryable);
    assert!(msg.error_message.as_deref().unwrap().starts_with("400 {"));
    assert!(spidair_provider::is_context_overflow(msg, 200_000));
    assert_eq!(mock.seen().len(), 1);

    let mock = Mock::start(vec![Reply::Status(429, vec![("retry-after", "3600")], "{}".into())]).await;
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, retryable) = last(&events);
    assert!(retryable);
    assert!(
        msg.error_message
            .as_deref()
            .unwrap()
            .starts_with("Server requested 3600s retry delay")
    );

    let mock = Mock::start(vec![Reply::Status(429, vec![("x-should-retry", "false")], "{}".into())]).await;
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    assert!(!last(&events).1);
}

/// A 400 names an element of the body that was sent. Blank blocks are not sent, so its number there is not the block's
/// number in the conversation, which is the one the repair of the conversation needs.
#[tokio::test]
async fn a_refused_element_of_an_answer_is_told_as_the_block_of_the_conversation_it_came_from() {
    for (element, block) in [(0, 1), (1, 3), (2, 4)] {
        let error = format!(
            r#"{{"type":"error","error":{{"type":"invalid_request_error","message":"messages.1.content.{element}.text: refused"}}}}"#
        );
        let mock = Mock::start(vec![Reply::Status(400, vec![], error)]).await;
        let model = model(ANTHROPIC, &mock.url);
        let mut req = request(ANTHROPIC, &mock.url);
        let answer = AssistantMessage {
            content: vec![
                ContentBlock::Thinking(ThinkingContent::default()),
                ContentBlock::text("one"),
                ContentBlock::text(" "),
                ContentBlock::text("two"),
                ContentBlock::text("three"),
            ],
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            stop_reason: StopReason::Stop,
            ..AssistantMessage::default()
        };
        req.messages.push(answer.into());
        req.messages.push(UserMessage::new("go on").into());
        let events = collect(provider_for(&model, key()).unwrap().as_ref(), req).await;
        let sent = mock.seen()[0].body["messages"][1]["content"].clone();
        let texts: Vec<&str> = sent
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert_eq!(texts, ["one", "two", "three"]);
        assert_eq!(
            last(&events).0.refusal(),
            Some(Refusal {
                message: 1,
                block: Some(block)
            }),
            "element {element}"
        );
    }
}

#[tokio::test]
async fn server_error_after_content_is_not_retried() {
    let chunks = vec![
        message_start(&json!({"input_tokens": 10})),
        block_start(0, &json!({"type": "text", "text": ""})),
        block_delta(0, &json!({"type": "text_delta", "text": "partial"})),
        event(
            "error",
            &json!({"type": "error", "error": {"type": "api_error", "message": "Internal server error"}}),
        ),
    ];
    let mock = Mock::start(vec![Reply::Sse(chunks)]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, retryable) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert_eq!(msg.text(), "partial");
    assert!(msg.error_message.as_deref().unwrap().contains("Internal server error"));
    assert!(retryable, "the agent may start a new turn");
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn malformed_and_truncated_streams_fail() {
    let provider = |url: &str| provider_for(&model(ANTHROPIC, url), key()).unwrap();
    let bad = vec![
        message_start(&json!({})),
        "event: content_block_start\ndata: {not json\n\n".to_owned(),
    ];
    let truncated = vec![message_start(&json!({})), block_start(0, &json!({"type": "text"}))];
    let unknown = vec![
        message_start(&json!({})),
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": "weird"}}),
        ),
    ];
    let refusal = vec![
        message_start(&json!({})),
        event(
            "message_delta",
            &json!({"type": "message_delta", "delta": {"stop_reason": "refusal"}}),
        ),
        event("message_stop", &json!({"type": "message_stop"})),
    ];
    let cases = [
        (bad, "Could not parse Anthropic SSE event content_block_start"),
        (truncated, "Anthropic stream ended before message_stop"),
        (unknown, "Unhandled stop reason: weird"),
        (refusal, "The model refused to complete the request"),
    ];
    for (chunks, want) in cases {
        let mock = Mock::start(vec![Reply::Sse(chunks)]).await;
        let events = collect(provider(&mock.url).as_ref(), request(ANTHROPIC, &mock.url)).await;
        let (msg, _) = last(&events);
        assert_eq!(msg.stop_reason, StopReason::Error);
        assert!(
            msg.error_message.as_deref().unwrap().starts_with(want),
            "{:?}",
            msg.error_message
        );
    }
    // No event at all is "ended without" a stop reason, a retryable failure with no content: it is sent again up to the
    // attempt budget (one request and three retries), then fails.
    let empty = ": nothing\n\n";
    let mock = Mock::start((0..4).map(|_| Reply::Sse(vec![empty.into()])).collect()).await;
    let events = collect(provider(&mock.url).as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Error);
    assert!(
        msg.error_message
            .as_deref()
            .unwrap()
            .starts_with("Anthropic stream ended without a stop reason"),
        "{:?}",
        msg.error_message
    );
    assert_eq!(mock.seen().len(), 4);
}

#[tokio::test]
async fn cancel_ends_with_aborted() {
    let chunks = vec![
        message_start(&json!({})),
        block_start(0, &json!({"type": "text", "text": ""})),
        block_delta(0, &json!({"type": "text_delta", "text": "start"})),
    ];
    let mock = Mock::start(vec![Reply::Hang(chunks)]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let cancel = CancelToken::new();
    let mut rx = provider.stream(request(ANTHROPIC, &mock.url), cancel.clone());
    let mut events = Vec::new();
    while let Some(ev) = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap() {
        if matches!(ev, AssistantEvent::TextDelta { .. }) {
            cancel.cancel();
        }
        events.push(ev);
    }
    let AssistantEvent::Error {
        reason,
        message,
        retryable,
    } = events.last().unwrap()
    else {
        panic!("expected an error");
    };
    assert_eq!(*reason, StopReason::Aborted);
    assert_eq!(message.stop_reason, StopReason::Aborted);
    assert_eq!(message.text(), "start");
    assert!(!retryable);
}

/// Reads from `sock` until the client closes the connection.
async fn until_closed(sock: &mut tokio::net::TcpStream) {
    let mut buf = [0u8; 8192];
    while sock.read(&mut buf).await.is_ok_and(|n| n > 0) {}
}

/// Reads the events until the first text delta arrives.
async fn until_first_text(rx: &mut tokio::sync::mpsc::Receiver<AssistantEvent>) {
    loop {
        match rx.recv().await {
            Some(AssistantEvent::TextDelta { .. }) => return,
            Some(_) => {}
            None => panic!("the stream ended before its first text"),
        }
    }
}

/// Writes a text delta every 50 ms over `sock`, like a working model streaming, then reads until the client closes it.
async fn stream_deltas_until_closed(sock: &mut tokio::net::TcpStream) {
    for i in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let delta = block_delta(0, &json!({"type": "text_delta", "text": format!("more {i}")}));
        if sock.write_all(delta.as_bytes()).await.is_err() {
            return;
        }
    }
    until_closed(sock).await;
}

/// Counts the panics on this thread: a panic in a spawned task on this current-thread runtime fails no test by itself.
fn count_local_panics() -> Arc<AtomicUsize> {
    let panics = Arc::new(AtomicUsize::new(0));
    let (seen, thread, report) = (panics.clone(), std::thread::current().id(), std::panic::take_hook());
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == thread {
            seen.fetch_add(1, Ordering::SeqCst);
        }
        report(info);
    }));
    panics
}

/// Accepts one connection, writes the SSE head when `head` (else nothing: the model has not answered yet), then says
/// it was reached and reads until the client closes the connection.
async fn accept_answered(
    listener: tokio::net::TcpListener,
    head: bool,
    reached: tokio::sync::mpsc::UnboundedSender<()>,
) {
    let Ok((mut sock, _)) = listener.accept().await else {
        return;
    };
    if head {
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        if sock.write_all(head.as_bytes()).await.is_err() {
            return;
        }
    }
    let _ = reached.send(());
    until_closed(&mut sock).await;
}

/// A reader that goes before any event still ends the request: the provider's first event (`Start`) cannot be sent, so
/// the connection closes; the same while the server has not sent its head yet (a long prefill).
#[tokio::test]
async fn a_dropped_reader_ends_the_request_before_any_event() {
    let panics = count_local_panics();
    for head_only in [true, false] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let provider = provider_for(&model(ANTHROPIC, &url), key()).unwrap();
        let rx = provider.stream(request(ANTHROPIC, &url), CancelToken::new());
        let (reached, mut ready) = tokio::sync::mpsc::unbounded_channel::<()>();
        let server = tokio::spawn(accept_answered(listener, head_only, reached));
        // The reader goes once the server is reached, so the request really is on its way.
        ready.recv().await.expect("the server was reached");
        drop(rx);
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("a stream nobody reads is ended")
            .unwrap();
        assert_eq!(panics.load(Ordering::SeqCst), 0, "the stream task ends without a panic");
    }
}

/// A reader that goes while the model is silent (no further event arrives) ends the request at once: the connection
/// closes although the server sends nothing more (it would go on thinking, and billing).
#[tokio::test]
async fn a_dropped_reader_ends_the_request_during_silence() {
    let panics = count_local_panics();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let provider = provider_for(&model(ANTHROPIC, &url), key()).unwrap();
    let mut rx = provider.stream(request(ANTHROPIC, &url), CancelToken::new());
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        sock.write_all(head.as_bytes()).await.unwrap();
        let first = [
            message_start(&json!({"input_tokens": 10})),
            block_start(0, &json!({"type": "text", "text": ""})),
            block_delta(0, &json!({"type": "text_delta", "text": "one"})),
        ]
        .concat();
        sock.write_all(first.as_bytes()).await.unwrap();
        // Silence from here: the model thinks, and only the client can end the request.
        until_closed(&mut sock).await;
    });
    tokio::time::timeout(Duration::from_secs(10), until_first_text(&mut rx))
        .await
        .expect("the first delta reaches the reader");
    drop(rx);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("a silent stream nobody reads is ended")
        .unwrap();
    assert_eq!(panics.load(Ordering::SeqCst), 0, "the stream task ends without a panic");
}

/// A reader that goes after the first text ends the request at the next delta: the server answers like a working model
/// (a delta every 50 ms) and sees the connection close.
#[tokio::test]
async fn a_dropped_reader_ends_the_request_at_the_next_delta() {
    let panics = count_local_panics();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let provider = provider_for(&model(ANTHROPIC, &url), key()).unwrap();
    let mut rx = provider.stream(request(ANTHROPIC, &url), CancelToken::new());
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
        sock.write_all(head.as_bytes()).await.unwrap();
        let first = [
            message_start(&json!({"input_tokens": 10})),
            block_start(0, &json!({"type": "text", "text": ""})),
            block_delta(0, &json!({"type": "text_delta", "text": "one"})),
        ]
        .concat();
        sock.write_all(first.as_bytes()).await.unwrap();
        // The answer goes on like a working model, until the client closes the connection.
        stream_deltas_until_closed(&mut sock).await;
    });
    tokio::time::timeout(Duration::from_secs(10), until_first_text(&mut rx))
        .await
        .expect("the first delta reaches the reader");
    drop(rx);
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("a stream nobody reads is ended")
        .unwrap();
    assert_eq!(panics.load(Ordering::SeqCst), 0, "the stream task ends without a panic");
}

/// A config that cannot be sent is reported before any request is made: an invalid header and an unknown API.
#[tokio::test]
async fn a_bad_config_is_an_error_before_any_request() {
    let mock = Mock::start(Vec::new()).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let mut req = request(ANTHROPIC, &mock.url);
    req.headers.insert("bad header".into(), "x".into());
    let events = collect(provider.as_ref(), req).await;
    assert_eq!(events.len(), 1);
    assert!(
        last(&events)
            .0
            .error_message
            .as_deref()
            .unwrap()
            .starts_with("config: bad header")
    );
    let mut unknown = model("no-such-api", "x");
    unknown.provider = "nowhere".into();
    let err = provider_for(&unknown, key()).err().unwrap();
    assert_eq!(
        err.to_string(),
        "config: model nowhere/m1: api \"no-such-api\" is not supported"
    );
}

#[tokio::test]
async fn connection_refused_is_retryable() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let provider = provider_for(&model(OPENAI, &url), key()).unwrap();
    let events = collect(provider.as_ref(), request(OPENAI, &url)).await;
    let (msg, retryable) = last(&events);
    assert!(msg.error_message.as_deref().unwrap().starts_with("Connection error: "));
    assert!(retryable);
}

#[tokio::test]
async fn openai_reasoning_text_tools_and_usage() {
    let chunk = |delta: Value, finish: Value| {
        data(
            &json!({"id": "chatcmpl-1", "model": "m1-q4", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}),
        )
    };
    let chunks = vec![
        chunk(json!({"role": "assistant", "reasoning_content": "think "}), Value::Null),
        chunk(json!({"reasoning_content": "more"}), Value::Null),
        chunk(json!({"content": "Let me run it."}), Value::Null),
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "bash", "arguments": "{\"cmd\":"}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"ls\"}"}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 1, "id": "call_2", "function": {"name": "read", "arguments": ""}}]}),
            Value::Null,
        ),
        chunk(json!({}), json!("tool_calls")),
        data(&json!({"id": "chatcmpl-1", "choices": [], "usage": {
            "prompt_tokens": 1000, "completion_tokens": 50,
            "prompt_tokens_details": {"cached_tokens": 800},
            "completion_tokens_details": {"reasoning_tokens": 20}
        }})),
        "data: [DONE]\n\n".to_owned(),
    ];
    let mock = Mock::start(vec![Reply::Sse(chunks)]).await;
    let mut req = request(OPENAI, &mock.url);
    req.thinking = ThinkingLevel::Medium;
    let provider = provider_for(&req.model, Auth::Bearer(Secret("tok".into()).into())).unwrap();
    let events = collect(provider.as_ref(), req).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    assert_eq!(msg.response_model.as_deref(), Some("m1-q4"));
    assert_eq!(msg.response_id.as_deref(), Some("chatcmpl-1"));
    assert_eq!(
        msg.content[0],
        ContentBlock::Thinking(ThinkingContent {
            thinking: "think more".into(),
            thinking_signature: Some("reasoning_content".into()),
            redacted: None,
        })
    );
    assert_eq!(msg.content[1].as_text(), Some("Let me run it."));
    let calls: Vec<_> = msg.tool_calls().collect();
    assert_eq!(calls[0].arguments, json!({"cmd": "ls"}));
    assert_eq!(
        (calls[1].id.as_str(), calls[1].arguments.clone()),
        ("call_2", json!({}))
    );
    let u = &msg.usage;
    assert_eq!((u.input, u.output, u.cache_read, u.reasoning), (200, 50, 800, Some(20)));
    assert!((u.cost.total - (200.0 * 3.0 + 50.0 * 15.0 + 800.0 * 0.3) / 1e6).abs() < 1e-12);
    let seen = &mock.seen()[0];
    assert_eq!(seen.path, "/chat/completions");
    assert_eq!(seen.headers["authorization"], "Bearer tok");
    assert_eq!(seen.body["reasoning_effort"], "medium");
}

#[tokio::test]
async fn openai_failures() {
    let provider = |url: &str| provider_for(&model(OPENAI, url), key()).unwrap();
    let text = data(&json!({"choices": [{"delta": {"content": "x"}}]}));
    let cases = [
        (vec![text.clone()], "Stream ended without finish_reason"),
        (
            vec![data(
                &json!({"choices": [{"delta": {}, "finish_reason": "content_filter"}]}),
            )],
            "Provider finish_reason: content_filter",
        ),
        (
            vec![
                text.clone(),
                data(&json!({"error": {"message": "upstream overloaded"}})),
            ],
            "upstream overloaded",
        ),
        (vec!["data: {oops\n\n".to_owned()], "Could not parse chunk"),
    ];
    for (chunks, want) in cases {
        let mock = Mock::start(vec![Reply::Sse(chunks)]).await;
        let events = collect(provider(&mock.url).as_ref(), request(OPENAI, &mock.url)).await;
        let (msg, _) = last(&events);
        assert_eq!(msg.stop_reason, StopReason::Error);
        assert!(
            msg.error_message.as_deref().unwrap().starts_with(want),
            "{:?}",
            msg.error_message
        );
    }
    // servers without finish_reason
    let mock = Mock::start(vec![Reply::Sse(vec![text])]).await;
    let mut req = request(OPENAI, &mock.url);
    req.model.compat = Some(json!({"supportsFinishReason": false}));
    let events = collect(provider(&mock.url).as_ref(), req).await;
    assert_eq!(last(&events).0.stop_reason, StopReason::Stop);
}

#[tokio::test]
async fn parallel_tool_calls_that_all_say_index_zero_stay_separate_calls() {
    // Some OpenAI-compatible servers number every tool call 0. A delta with a new id is a new call, and a delta with no id
    // continues the latest call with its index.
    let chunk = |delta: Value, finish: Value| {
        data(
            &json!({"id": "chatcmpl-2", "model": "m1-q4", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]}),
        )
    };
    let chunks = vec![
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_a", "function": {"name": "read", "arguments": "{\"path\":"}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"a\"}"}}]}),
            Value::Null,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_b", "function": {"name": "bash", "arguments": "{\"cmd\":\"ls\"}"}}]}),
            Value::Null,
        ),
        chunk(json!({}), json!("tool_calls")),
        "data: [DONE]\n\n".to_owned(),
    ];
    let mock = Mock::start(vec![Reply::Sse(chunks)]).await;
    let req = request(OPENAI, &mock.url);
    let provider = provider_for(&req.model, Auth::Bearer(Secret("tok".into()).into())).unwrap();
    let events = collect(provider.as_ref(), req).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
    let calls: Vec<_> = msg
        .tool_calls()
        .map(|c| (c.id.as_str(), c.name.as_str(), c.arguments.clone()))
        .collect();
    assert_eq!(
        calls,
        [
            ("call_a", "read", json!({"path": "a"})),
            ("call_b", "bash", json!({"cmd": "ls"})),
        ]
    );
}

#[tokio::test]
async fn an_answer_after_a_retry_keeps_nothing_of_the_failed_attempt() {
    let failed =
        data(&json!({"id": "chatcmpl-1", "model": "spare", "choices": [{"delta": {}, "finish_reason": "error"}]}));
    let answer =
        data(&json!({"id": "chatcmpl-2", "choices": [{"delta": {"content": "Four."}, "finish_reason": "stop"}]}));
    let mock = Mock::start(vec![Reply::Sse(vec![failed]), Reply::Sse(vec![answer])]).await;
    let provider = provider_for(&model(OPENAI, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(OPENAI, &mock.url)).await;
    assert_eq!(mock.seen().len(), 2);
    let (msg, _) = last(&events);
    assert_eq!((msg.stop_reason, msg.text().as_str()), (StopReason::Stop, "Four."));
    assert_eq!(msg.error_message, None, "a good answer carries no error");
    assert_eq!(msg.response_id.as_deref(), Some("chatcmpl-2"));
    assert_eq!(msg.response_model, None);
}

/// A 200 whose body is a JSON error object or array, not an event stream: the error is shown once, with or without a
/// JSON content type, and however the body is spaced.
#[tokio::test]
async fn a_200_json_error_body_is_the_error() {
    type Headers = Vec<(&'static str, &'static str)>;
    let cases: [(&str, Headers, &str); 4] = [
        (
            "with a json content type",
            vec![("content-type", "application/json")],
            r#"{"error":{"message":"model not loaded"}}"#,
        ),
        (
            "without one",
            vec![("content-type", "text/plain")],
            r#"{"error":{"message":"model not loaded"}}"#,
        ),
        (
            "pretty-printed after a byte order mark",
            vec![("content-type", "text/plain")],
            "\u{feff}\n  {\n    \"error\": {\n      \"message\": \"model not loaded\"\n    }\n  }\n",
        ),
        (
            "a json array",
            vec![("content-type", "text/plain")],
            r#"[{"error":{"message":"model not loaded"}}]"#,
        ),
    ];
    for (what, headers, body) in cases {
        let mock = Mock::start(
            (0..4)
                .map(|_| Reply::Status(200, headers.clone(), (*body).to_owned()))
                .collect(),
        )
        .await;
        let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
        let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
        let (msg, _) = last(&events);
        assert_eq!(msg.stop_reason, StopReason::Error, "{what}");
        let error = msg.error_message.clone().unwrap_or_default();
        assert!(error.contains("model not loaded"), "{what}: {error}");
        assert_eq!(
            mock.seen().len(),
            1,
            "{what}: a real error is not retried as a truncated stream"
        );
    }
}

/// A JSON error body is read from what the body held before its first event, at most the first 8 KiB: white space
/// up to that bound before the object changes nothing, white space beyond it pushes the object out of what was read.
#[tokio::test]
async fn a_json_error_body_is_read_up_to_the_first_8_kib_and_no_further() {
    let json = r#"{"error":{"message":"model not loaded"}}"#;
    // (white space in chunks before the object, whether it is read as the JSON error, attempts)
    let cases = [
        (
            "white space within the peek",
            vec![" ".repeat(2000), json.to_owned()],
            true,
            1,
        ),
        (
            "white space beyond the peek",
            vec![" ".repeat(2000), format!("{}{}", " ".repeat(7000), json)],
            false,
            4,
        ),
    ];
    for (what, chunks, is_json, attempts) in cases {
        let mock = Mock::start((0..attempts).map(|_| Reply::Sse(chunks.clone())).collect()).await;
        let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
        let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
        let (msg, _) = last(&events);
        assert_eq!(msg.stop_reason, StopReason::Error, "{what}");
        let error = msg.error_message.clone().unwrap_or_default();
        if is_json {
            assert!(error.contains("model not loaded"), "{what}: {error}");
        } else {
            assert!(!error.contains("model not loaded"), "{what}: {error}");
            assert!(
                error.starts_with("Anthropic stream ended without a stop reason"),
                "{what}: {error}"
            );
        }
        assert_eq!(mock.seen().len(), attempts, "{what}");
    }
}

/// A body that starts with a JSON-looking line followed by real events is read as an event stream (the event count is
/// not zero), and the first JSON line before the events is not taken for a JSON error body.
#[tokio::test]
async fn a_json_looking_prefix_before_events_does_not_hide_the_stream() {
    let prefix = "{\"error\":{\"message\":\"model not loaded\"}}\n\n";
    let body = format!("{prefix}{}", text_stream("ok").concat());
    let mock = Mock::start(vec![Reply::Sse(vec![body])]).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, _) = last(&events);
    assert_eq!((msg.stop_reason, msg.text().as_str()), (StopReason::Stop, "ok"));
}

/// The same for an event delivered only when the body ends (no closing blank line): the event count after
/// `sse.finish` makes the stream an event stream, not a JSON error body.
#[tokio::test]
async fn an_event_at_the_end_after_a_json_looking_prefix_is_not_a_json_error() {
    let prefix = "{\"error\":{\"message\":\"model not loaded\"}}\n\n";
    let start =
        json!({"type": "message_start", "message": {"id": "msg_1", "model": "m1", "usage": {"input_tokens": 10}}});
    let body = format!("{prefix}event: message_start\ndata: {start}\n");
    let mock = Mock::start((0..4).map(|_| Reply::Sse(vec![body.clone()])).collect()).await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, _) = last(&events);
    assert_eq!(msg.stop_reason, StopReason::Error);
    let error = msg.error_message.clone().unwrap_or_default();
    assert!(
        error.starts_with("Anthropic stream ended before message_stop"),
        "{error}"
    );
    assert!(!error.contains("model not loaded"), "{error}");
}

/// An event that ends the body without its closing blank line is still delivered when the body ends.
#[tokio::test]
async fn an_event_without_a_trailing_blank_line_at_the_end_is_delivered() {
    let body = format!(
        "event: message_start\ndata: {}\n",
        json!({"type": "message_start", "message": {"id": "msg_1", "model": "m1", "usage": {"input_tokens": 10}}})
    );
    let mock = Mock::start(
        (0..4)
            .map(|_| Reply::Status(200, vec![("content-type", "text/event-stream")], body.clone()))
            .collect(),
    )
    .await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, _) = last(&events);
    // message_start was applied, so the stream is known to have started and is said to have ended before message_stop.
    assert_eq!(msg.stop_reason, StopReason::Error);
    let error = msg.error_message.clone().unwrap_or_default();
    assert!(
        error.starts_with("Anthropic stream ended before message_stop"),
        "{error}"
    );
}

/// An event stream is read as a stream whatever its content type says: a gateway may label it `application/json`.
#[tokio::test]
async fn an_event_stream_under_a_json_content_type_is_read_as_a_stream() {
    let mock = Mock::start(vec![Reply::Status(
        200,
        vec![("content-type", "application/json")],
        text_stream("ok").concat(),
    )])
    .await;
    let provider = provider_for(&model(ANTHROPIC, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(ANTHROPIC, &mock.url)).await;
    let (msg, _) = last(&events);
    assert_eq!((msg.stop_reason, msg.text().as_str()), (StopReason::Stop, "ok"));
    assert_eq!(mock.seen().len(), 1);
}

#[tokio::test]
async fn an_openai_stream_error_keeps_its_code_so_a_transient_one_is_retried() {
    let failed = data(&json!({"error": {"code": 502, "message": "Provider returned error"}}));
    let answer = data(&json!({"id": "chatcmpl-2", "choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]}));
    let mock = Mock::start(vec![Reply::Sse(vec![failed]), Reply::Sse(vec![answer])]).await;
    let provider = provider_for(&model(OPENAI, &mock.url), key()).unwrap();
    let events = collect(provider.as_ref(), request(OPENAI, &mock.url)).await;
    let (msg, _) = last(&events);
    assert_eq!((msg.stop_reason, msg.text().as_str()), (StopReason::Stop, "ok"));
    assert_eq!(mock.seen().len(), 2, "the 502 in the chunk was retried");
}

/// Answers every request on `sock` until the client closes it.
async fn serve_kept_alive(mut sock: tokio::net::TcpStream, reply: String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = Vec::new();
    loop {
        // A request is complete with its head and `content-length` bytes of body.
        let whole = buf.windows(4).position(|w| w == b"\r\n\r\n").and_then(|head| {
            let text = String::from_utf8_lossy(&buf[..head]).to_lowercase();
            let len = text.split("content-length: ").nth(1)?.split("\r\n").next()?;
            Some(head + 4 + len.parse::<usize>().ok()?)
        });
        match whole {
            Some(end) if buf.len() >= end => {
                buf.drain(..end);
                if sock.write_all(reply.as_bytes()).await.is_err() {
                    return;
                }
            }
            _ => match sock.read_buf(&mut buf).await {
                Ok(n) if n > 0 => {}
                _ => return,
            },
        }
    }
}

#[tokio::test]
async fn a_new_provider_goes_on_with_the_open_connection_of_the_last_one() {
    // A model switch builds a new provider: it does not pay for another connection and TLS handshake.
    let answer = data(&json!({"choices": [{"delta": {"content": "x"}, "finish_reason": "stop"}]}));
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{answer}",
        answer.len()
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let opened = Arc::clone(&connections);
    tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            opened.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(serve_kept_alive(sock, reply.clone()));
        }
    });
    for _ in 0..10 {
        let provider = provider_for(&model(OPENAI, &url), key()).unwrap();
        let events = collect(provider.as_ref(), request(OPENAI, &url)).await;
        assert_eq!(last(&events).0.text(), "x");
    }
    // A connection may still be on its way back to the pool when the next request starts, so not every one is reused.
    let connections = connections.load(Ordering::SeqCst);
    assert!(connections < 10, "ten providers opened {connections} connections");
}
