//! A typed prompt is stored as text blocks, like Pi's `normalizePromptInput`; old plain-string user messages still
//! read and write back unchanged.

use serde_json::Value;
use spidair_types::{ContentBlock, Message, UserContent, UserMessage};

#[expect(clippy::unwrap_used, reason = "test helper: a bad literal should fail loudly")]
fn to_json(m: &Message) -> String {
    serde_json::to_string(m).unwrap()
}

#[test]
fn typed_prompt_serialises_like_pi() {
    // Pi: {"role":"user","content":[{"type":"text","text":"hi"}],"timestamp":N} (fixtures/pi-messages.jsonl)
    let msg = Message::User(UserMessage {
        timestamp: 1_795_806_110_798,
        ..UserMessage::new("hi")
    });
    assert_eq!(
        to_json(&msg),
        r#"{"role":"user","content":[{"type":"text","text":"hi"}],"timestamp":1795806110798}"#
    );
}

#[test]
fn typed_prompt_is_text_blocks_in_memory() {
    let msg = UserMessage::new("hi");
    assert_eq!(msg.content, UserContent::Blocks(vec![ContentBlock::text("hi")]));
    assert_eq!(msg.content.text(), "hi");
}

#[test]
fn old_plain_string_form_round_trips_byte_for_byte() {
    let raw = r#"{"role":"user","content":"plain string content","timestamp":1795807487184,"attribution":{"source":"editor"}}"#;
    let msg: Message = serde_json::from_str(raw).unwrap();
    let Message::User(u) = &msg else {
        panic!("not a user message: {msg:?}")
    };
    assert_eq!(u.content, UserContent::Text("plain string content".to_owned()));
    assert_eq!(u.content.text(), "plain string content");
    assert_eq!(to_json(&msg), raw);
    assert_eq!(
        serde_json::to_value(&msg).unwrap(),
        serde_json::from_str::<Value>(raw).unwrap()
    );
}

#[test]
fn text_then_images_keep_their_order() {
    let msg = Message::User(UserMessage {
        timestamp: 7,
        ..UserMessage::new(vec![
            ContentBlock::text("look"),
            ContentBlock::image("AA", "image/png"),
            ContentBlock::image("BB", "image/jpeg"),
        ])
    });
    assert_eq!(
        to_json(&msg),
        concat!(
            r#"{"role":"user","content":[{"type":"text","text":"look"},"#,
            r#"{"type":"image","data":"AA","mimeType":"image/png"},"#,
            r#"{"type":"image","data":"BB","mimeType":"image/jpeg"}],"timestamp":7}"#
        )
    );
}
