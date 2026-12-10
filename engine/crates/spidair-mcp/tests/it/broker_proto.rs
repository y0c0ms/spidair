//! The request line cap of the broker protocol (`src/broker_proto.rs`): a line over the cap is `TooLong`, one at the cap is a
//! `Line`.

use spidair_mcp::broker_proto::{LineRead, read_line_capped};
use tokio::io::BufReader;

#[tokio::test]
async fn a_line_over_the_cap_is_too_long_and_one_at_the_cap_is_a_line() {
    let mut buf = Vec::new();
    let mut over = BufReader::new(&b"123456789\n"[..]);
    assert!(matches!(
        read_line_capped(&mut over, &mut buf, 8).await.unwrap(),
        LineRead::TooLong
    ));
    let mut at = BufReader::new(&b"12345678\n"[..]);
    assert!(matches!(
        read_line_capped(&mut at, &mut buf, 8).await.unwrap(),
        LineRead::Line
    ));
    assert_eq!(buf, b"12345678");
}

#[test]
fn a_tool_error_reply_says_is_error() {
    use spidair_mcp::broker_proto::Reply;
    let json = serde_json::to_value(Reply::content(7, Vec::new(), true)).unwrap();
    assert_eq!(json["is_error"], true, "{json}");
    let ok = serde_json::to_value(Reply::content(7, Vec::new(), false)).unwrap();
    assert_eq!(ok["is_error"], false, "{ok}");
}
