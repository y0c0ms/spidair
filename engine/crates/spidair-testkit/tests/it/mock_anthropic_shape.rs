//! The mock answers a body the API would refuse with the API's 400, and such a body takes no scripted reply.

#![expect(clippy::expect_used, reason = "test helpers fail the test loudly")]

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Posts `payload` to `/v1/messages` and returns the whole response (the mock closes the connection after it).
pub(crate) async fn send(base: &str, payload: &Value) -> String {
    send_with(base, payload, "").await
}

/// As [`send`], with more header lines (each ends in a line break).
pub(crate) async fn send_with(base: &str, payload: &Value, headers: &str) -> String {
    let addr = base.trim_start_matches("http://");
    let mut sock = TcpStream::connect(addr).await.expect("connect to mock");
    let body = payload.to_string();
    let req = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {addr}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         {headers}Connection: close\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.expect("write request");
    let mut out = Vec::new();
    sock.read_to_end(&mut out).await.expect("read response");
    String::from_utf8(out).expect("utf-8 response")
}

#[tokio::test]
async fn a_body_the_api_refuses_gets_its_400_and_no_scripted_reply() {
    let mock = MockAnthropic::start(vec![Reply::Text("ok".into())]).await;
    mock.expect_refusals(1);
    let refused = json!({"model": "m", "messages": [{"role": "assistant", "content": "hi"}]});
    let resp = send(&mock.base_url(), &refused).await;
    assert!(resp.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{resp}");
    let body: Value = serde_json::from_str(resp.split("\r\n\r\n").nth(1).expect("a body")).expect("JSON error body");
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("first message must use the \"user\" role")),
        "{body}"
    );
    assert_eq!(mock.exhausted(), 0);

    let valid = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
    let resp = send(&mock.base_url(), &valid).await;
    assert!(resp.starts_with("HTTP/1.1 200 OK\r\n"), "{resp}");
    assert_eq!(mock.exhausted(), 0, "the refused body took the scripted reply");
    assert_eq!(mock.requests().len(), 2);
}

/// A user turn with one image of `width` x `height` pixels: a GIF whose header carries the size (the mock reads only the header).
fn turn_with_image(width: u16, height: u16) -> Value {
    let mut gif = b"GIF89a".to_vec();
    gif.extend_from_slice(&width.to_le_bytes());
    gif.extend_from_slice(&height.to_le_bytes());
    let data = spidair_image::to_base64(&gif);
    let image = json!({"type": "image", "source": {"type": "base64", "media_type": "image/gif", "data": data}});
    json!({"role": "user", "content": [{"type": "text", "text": "look"}, image]})
}

/// `count` user turns, each with one image of `width` x `height` pixels, and an assistant turn to end on.
fn images_body(count: usize, width: u16, height: u16) -> Value {
    let mut turns: Vec<Value> = (0..count).map(|_| turn_with_image(width, height)).collect();
    turns.push(json!({"role": "assistant", "content": "ok"}));
    json!({"model": "m", "messages": turns})
}

#[tokio::test]
async fn an_image_over_2000_px_is_refused_among_more_than_20_images_and_taken_with_20() {
    let mock = MockAnthropic::start(vec![Reply::Text("ok".into()), Reply::Text("ok".into())]).await;
    mock.expect_refusals(1);
    let refused = send(&mock.base_url(), &images_body(21, 2500, 800)).await;
    assert!(refused.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{refused}");
    assert!(
        refused.contains(
            "messages.0.content.1.image.source.base64.data: At least one of the image dimensions exceed max allowed size for many-image requests: 2000 pixels"
        ),
        "{refused}"
    );
    let taken = send(&mock.base_url(), &images_body(20, 2500, 800)).await;
    assert!(taken.starts_with("HTTP/1.1 200 OK\r\n"), "{taken}");
}

#[tokio::test]
async fn an_image_over_8000_px_is_refused_in_any_request() {
    let mock = MockAnthropic::start(vec![Reply::Text("ok".into())]).await;
    mock.expect_refusals(1);
    let refused = send(&mock.base_url(), &images_body(1, 8001, 10)).await;
    assert!(refused.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{refused}");
    assert!(refused.contains("exceed max allowed size: 8000 pixels"), "{refused}");
}
