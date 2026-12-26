//! The replies of the broker protocol (`src/broker_proto.rs`).

#[test]
fn a_tool_error_reply_says_is_error() {
    use spidair_mcp::broker_proto::Reply;
    let json = serde_json::to_value(Reply::content(7, Vec::new(), true)).unwrap();
    assert_eq!(json["is_error"], true, "{json}");
    let ok = serde_json::to_value(Reply::content(7, Vec::new(), false)).unwrap();
    assert_eq!(ok["is_error"], false, "{ok}");
}
