//! The mock Anthropic server answers a raw HTTP request with the scripted SSE events, in order, and records it.

#![expect(clippy::expect_used, reason = "test helpers fail the test loudly")]

use serde_json::json;
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// POSTs `body` to `/v1/messages` over a raw socket and returns the whole response (the server closes the socket).
async fn post(base: &str, key: &str, body: &serde_json::Value) -> String {
    let addr = base.trim_start_matches("http://");
    let mut sock = TcpStream::connect(addr).await.expect("connect to mock");
    let payload = body.to_string();
    let req = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {addr}\r\nx-api-key: {key}\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    sock.write_all(req.as_bytes()).await.expect("write request");
    let mut out = Vec::new();
    sock.read_to_end(&mut out).await.expect("read response");
    String::from_utf8(out).expect("utf-8 response")
}

/// The `event:` names of an SSE body, in order.
fn event_names(resp: &str) -> Vec<&str> {
    resp.lines().filter_map(|l| l.strip_prefix("event: ")).collect()
}

/// The concatenated `delta.<key>` strings of the SSE `data:` lines in `resp`.
fn delta_text(resp: &str, key: &str) -> String {
    resp.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str::<serde_json::Value>(d).ok())
        .filter_map(|v| v["delta"][key].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn scripted_replies_are_served_in_order_and_recorded() {
    let mock = MockAnthropic::start(vec![
        Reply::Text("hello world".into()),
        Reply::ToolUse {
            id: "toolu_1".into(),
            name: "read".into(),
            input: json!({"path": "src/a.rs"}),
            then_text: "done".into(),
        },
        Reply::Error {
            status: 429,
            body: "{\"error\":\"busy\"}".into(),
        },
    ])
    .await;
    assert!(mock.base_url().starts_with("http://127.0.0.1:"));
    assert!(!mock.base_url().ends_with('/'));

    let body = json!({"model": "m1", "stream": true, "messages": [{"role": "user", "content": "hi"}]});

    // 1: text, streamed as message_start, block start, two text deltas, block stop, message_delta, message_stop.
    let resp = post(&mock.base_url(), "test-key", &body).await;
    assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
    assert!(resp.contains("content-type: text/event-stream"), "{resp}");
    assert_eq!(
        event_names(&resp),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    let deltas = delta_text(&resp, "text");
    assert_eq!(deltas, "hello world");
    assert!(resp.contains("\"stop_reason\":\"end_turn\""), "{resp}");

    // 2: tool_use, its input streamed as input_json_delta, stop_reason tool_use.
    let resp = post(&mock.base_url(), "test-key", &body).await;
    assert_eq!(
        event_names(&resp),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert!(resp.contains("\"type\":\"tool_use\""), "{resp}");
    assert!(
        resp.contains("\"id\":\"toolu_1\"") && resp.contains("\"name\":\"read\""),
        "{resp}"
    );
    assert!(resp.contains("\"stop_reason\":\"tool_use\""), "{resp}");
    let partial = delta_text(&resp, "partial_json");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&partial).expect("partial_json joins to JSON"),
        json!({"path": "src/a.rs"})
    );

    // 3: the request after a tool_use gets then_text, not the script's next entry.
    let resp = post(&mock.base_url(), "test-key", &body).await;
    assert_eq!(delta_text(&resp, "text"), "done");

    // 4: the scripted error, with its status and body.
    let resp = post(&mock.base_url(), "test-key", &body).await;
    assert!(resp.starts_with("HTTP/1.1 429 "), "{resp}");
    assert!(resp.ends_with("{\"error\":\"busy\"}"), "{resp}");

    // 5: script exhausted.
    let resp = post(&mock.base_url(), "test-key", &body).await;
    assert_eq!(delta_text(&resp, "text"), "mock: script exhausted");
    assert_eq!(mock.exhausted(), 1);

    let requests = mock.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0], body);
    let headers = mock.headers();
    assert_eq!(headers.len(), 5);
    assert!(
        headers[0].contains(&("x-api-key".to_owned(), "test-key".to_owned())),
        "{:?}",
        headers[0]
    );
}

#[tokio::test]
async fn chunked_request_is_refused_loudly() {
    let mock = MockAnthropic::start(vec![Reply::Text("unused".into())]).await;
    let addr = mock.base_url().trim_start_matches("http://").to_owned();
    let mut sock = TcpStream::connect(&addr).await.expect("connect to mock");
    let req =
        "POST /v1/messages HTTP/1.1\r\nHost: x\r\ntransfer-encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n";
    sock.write_all(req.as_bytes()).await.expect("write request");
    let mut out = String::new();
    sock.read_to_string(&mut out).await.expect("read response");
    assert!(out.starts_with("HTTP/1.1 400 "), "{out}");
    assert!(out.contains("chunked request bodies are not supported"), "{out}");
    assert_eq!(mock.requests(), Vec::<serde_json::Value>::new());
}
