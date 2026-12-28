//! `Reply::Slow` streams its text in paced deltas, and a client can abort the stream after the first one.

#![expect(clippy::expect_used, reason = "test helpers fail the test loudly")]

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Five deltas of at most four characters each.
const TEXT: &str = "the quick brown fox";
const DELAY: Duration = Duration::from_millis(100);

/// Sends a streaming POST to `/v1/messages` and returns the open socket.
async fn post(base: &str) -> TcpStream {
    let addr = base.trim_start_matches("http://");
    let mut sock = TcpStream::connect(addr).await.expect("connect to mock");
    let payload = json!({"model": "m", "stream": true, "messages": [{"role": "user", "content": "hi"}]}).to_string();
    let req = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {addr}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         Connection: close\r\n\r\n{payload}",
        payload.len()
    );
    sock.write_all(req.as_bytes()).await.expect("write request");
    sock
}

/// The `data:` payloads of the SSE events in `resp` that are text deltas, in order.
fn text_deltas(resp: &str) -> Vec<String> {
    resp.lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter(|v| v["delta"]["type"] == "text_delta")
        .filter_map(|v| v["delta"]["text"].as_str().map(str::to_owned))
        .collect()
}

#[tokio::test]
async fn slow_reply_streams_paced_deltas_that_concatenate_to_the_text() {
    let mock = MockAnthropic::start(vec![Reply::Slow {
        text: TEXT.into(),
        chunk_delay: DELAY,
    }])
    .await;

    let started = Instant::now();
    let mut sock = post(&mock.base_url()).await;
    let mut out = Vec::new();
    sock.read_to_end(&mut out).await.expect("read stream");
    let elapsed = started.elapsed();

    let resp = String::from_utf8(out).expect("utf-8 response");
    assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
    let deltas = text_deltas(&resp);
    assert_eq!(deltas.concat(), TEXT);
    assert_eq!(deltas.len(), 5, "{deltas:?}");
    assert!(
        elapsed >= DELAY * 5,
        "one delay before each of the 5 deltas, got {elapsed:?}"
    );
    assert!(resp.contains("\"stop_reason\":\"end_turn\""), "{resp}");
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn client_can_abort_a_slow_reply_after_its_first_delta() {
    let mock = MockAnthropic::start(vec![
        Reply::Slow {
            text: TEXT.into(),
            chunk_delay: DELAY,
        },
        Reply::Text("after".into()),
    ])
    .await;

    let mut sock = post(&mock.base_url()).await;
    let mut buf = vec![0u8; 4096];
    let n = sock.read(&mut buf).await.expect("read first bytes");
    let first = String::from_utf8_lossy(&buf[..n]).into_owned();
    assert!(first.starts_with("HTTP/1.1 200 OK\r\n"), "{first}");
    assert!(
        !first.contains("message_stop"),
        "the stream must still be open: {first}"
    );

    drop(sock);

    let mut sock = post(&mock.base_url()).await;
    let mut out = Vec::new();
    sock.read_to_end(&mut out).await.expect("read stream after the abort");
    let resp = String::from_utf8(out).expect("utf-8 response");
    assert_eq!(text_deltas(&resp).concat(), "after", "{resp}");
    assert_eq!(mock.requests().len(), 2);
}
