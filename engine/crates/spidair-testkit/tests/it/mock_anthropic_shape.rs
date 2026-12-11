//! The mock answers a body the API would refuse with the API's 400, and such a body takes no scripted reply.

#![expect(clippy::expect_used, reason = "test helpers fail the test loudly")]

use serde_json::{Value, json};
use spidair_testkit::mock_anthropic::{MockAnthropic, Reply};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Posts `payload` to `/v1/messages` and returns the whole response (the mock closes the connection after it).
async fn send(base: &str, payload: &Value) -> String {
    let addr = base.trim_start_matches("http://");
    let mut sock = TcpStream::connect(addr).await.expect("connect to mock");
    let body = payload.to_string();
    let req = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {addr}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         Connection: close\r\n\r\n{body}",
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
