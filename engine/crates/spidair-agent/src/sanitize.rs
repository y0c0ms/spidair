//! The sanitize pass (step 2 of the self-heal ladder, `heal`): the repairs that make every block of the conversation one the
//! API takes, whatever the history holds. It is deterministic and changes only blocks the API would refuse, so a session
//! that needed it is the same bytes after every later build (the repairs are kept in the session).
//!
//! The rules: control characters go out of text, except line breaks and tabs; a text block that is empty or only
//! whitespace becomes a note; an image the API would refuse (base64, media type, its own bytes, a readable and complete
//! image of at most 8000 pixels a side and 5 MB) becomes a note; a thinking block (its signature may be refused, and the
//! engine cannot check it) becomes its text; a tool result over [`TOOL_OUTPUT_LIMIT`] or with no call before it becomes a
//! note. A tool call is kept (its id pairs with the result).

use std::collections::HashSet;

use spidair_types::{ContentBlock, Message, RepairSpec, UserContent, note};

/// The most bytes of text one tool result may carry (the limit the testkit's mock enforces too: the API publishes none).
pub(crate) const TOOL_OUTPUT_LIMIT: usize = 1_048_576;

/// The longest side of an image the API takes (any request).
const MAX_IMAGE_SIDE: u32 = 8000;
/// The base64 length of one image the API takes.
const MAX_IMAGE_BASE64: usize = 5_000_000;
/// The media types the API takes.
const MEDIA_TYPES: [&str; 4] = ["image/jpeg", "image/png", "image/gif", "image/webp"];
/// The last bytes of a complete PNG.
const PNG_END: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];

/// The repairs of the conversation, in message order (a message's repairs before the next message's). The message at `protect`
/// (the new prompt, which the user wrote) is never repaired.
pub(crate) fn repairs(messages: &[Message], protect: Option<usize>) -> Vec<RepairSpec> {
    let mut calls: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if Some(index) == protect {
            continue;
        }
        match message {
            Message::User(m) => blocks(index, &m.content, &mut out),
            Message::Custom(m) => blocks(index, &m.content, &mut out),
            Message::Assistant(m) => {
                calls.extend(m.tool_calls().map(|c| c.id.as_str()));
                out.extend(block_specs(index, &m.content, assistant_block));
            }
            Message::ToolResult(r) => {
                let total: usize = r.content.iter().map(text_len).sum();
                if total > TOOL_OUTPUT_LIMIT {
                    out.push(spec(
                        index,
                        None,
                        note("tool output", "larger than the limit"),
                        "tool output too large",
                    ));
                } else if !calls.contains(r.tool_call_id.as_str()) {
                    out.push(spec(
                        index,
                        None,
                        note("tool output", "no call before it"),
                        "tool output without a call",
                    ));
                } else {
                    out.extend(block_specs(index, &r.content, content_block));
                }
            }
            _ => {}
        }
    }
    out
}

/// The repairs of the blocks `repair` names, with their positions.
fn block_specs(
    index: usize,
    blocks: &[ContentBlock],
    repair: impl Fn(&ContentBlock) -> Option<(ContentBlock, &'static str)>,
) -> Vec<RepairSpec> {
    blocks
        .iter()
        .enumerate()
        .filter_map(|(block, b)| repair(b).map(|(replacement, reason)| spec(index, Some(block), replacement, reason)))
        .collect()
}

fn spec(index: usize, block: Option<usize>, replacement: ContentBlock, reason: &str) -> RepairSpec {
    RepairSpec {
        index,
        block,
        replacement,
        reason: reason.to_owned(),
    }
}

/// The repairs of a user or custom message's content: a text is one block (block 0), blocks are their own.
fn blocks(index: usize, content: &UserContent, out: &mut Vec<RepairSpec>) {
    match content {
        UserContent::Text(text) => {
            if let Some((replacement, reason)) = text_block(text) {
                out.push(spec(index, Some(0), replacement, reason));
            }
        }
        UserContent::Blocks(blocks) => out.extend(block_specs(index, blocks, content_block)),
    }
}

/// An assistant block's repair: a thinking block becomes its text; the rest is a content block.
fn assistant_block(block: &ContentBlock) -> Option<(ContentBlock, &'static str)> {
    match block {
        ContentBlock::Thinking(t) if t.thinking.trim().is_empty() => {
            Some((note("thinking", "empty"), "empty thinking"))
        }
        ContentBlock::Thinking(t) => Some((ContentBlock::text(clean(&t.thinking)), "thinking as text")),
        other => content_block(other),
    }
}

/// A block's repair (text or image); `None` when the API takes it as it is.
fn content_block(block: &ContentBlock) -> Option<(ContentBlock, &'static str)> {
    match block {
        ContentBlock::Text(t) => text_block(&t.text),
        ContentBlock::Image(image) => {
            image_problem(&image.data, &image.mime_type).map(|reason| (note("image", reason), reason))
        }
        _ => None,
    }
}

/// A text's repair: the text without control characters, or a note when nothing is left; `None` when it is unchanged.
fn text_block(text: &str) -> Option<(ContentBlock, &'static str)> {
    let cleaned = clean(text);
    if cleaned.trim().is_empty() {
        return Some((note("text", "empty text"), "empty text"));
    }
    (cleaned != text).then(|| (ContentBlock::text(cleaned), "control characters"))
}

/// The text without control characters, except line breaks and tabs.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

/// The reason the API would refuse an image, when it would (base64, media type, its own bytes, its size).
fn image_problem(data: &str, declared: &str) -> Option<&'static str> {
    if data.len() > MAX_IMAGE_BASE64 {
        return Some("larger than the limit");
    }
    let Some(bytes) = spidair_image::from_base64(data) else {
        return Some("invalid base64");
    };
    if !MEDIA_TYPES.contains(&declared) {
        return Some("unsupported media type");
    }
    let Some(actual) = sniff(&bytes) else {
        return Some("not a supported image");
    };
    if actual != declared {
        return Some("media type does not match the data");
    }
    if actual == "image/png" && !bytes.ends_with(&PNG_END) {
        return Some("incomplete PNG");
    }
    match spidair_image::dimensions(&bytes) {
        Some((w, h)) if w.max(h) <= MAX_IMAGE_SIDE => None,
        Some(_) => Some("larger than the limit"),
        None => Some("not readable"),
    }
}

/// The media type the first bytes of an image say, when they say one of the four the API takes.
fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// The bytes of text a content block carries.
fn text_len(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text(t) => t.text.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::{AssistantMessage, StopReason, ThinkingContent, ToolCall, ToolResultMessage, UserMessage};

    fn user(blocks: Vec<ContentBlock>) -> Message {
        Message::User(UserMessage::new(blocks))
    }

    #[test]
    fn control_characters_leave_text_and_line_breaks_and_tabs_stay() {
        assert_eq!(clean("a\u{1}b\n\tc\u{7}"), "ab\n\tc");
        assert_eq!(text_block("plain"), None, "a valid text is left alone");
        assert_eq!(text_block("  \n ").map(|(_, r)| r), Some("empty text"));
    }

    #[test]
    fn an_invalid_image_is_a_note_and_a_valid_one_is_left_alone() {
        let good = spidair_image::to_base64(b"\x89PNG\r\n\x1a\n\0\0\0\0IEND\xae\x42\x60\x82");
        assert_eq!(
            image_problem(&good, "image/png"),
            Some("not readable"),
            "a PNG with no header is not readable"
        );
        assert_eq!(image_problem("!!", "image/png"), Some("invalid base64"));
        assert_eq!(image_problem(&good, "image/bmp"), Some("unsupported media type"));
        assert_eq!(
            image_problem(&good, "image/jpeg"),
            Some("media type does not match the data")
        );
        let corrupt = spidair_image::to_base64(b"\x89PNG\r\n\x1a\nnothing");
        assert_eq!(image_problem(&corrupt, "image/png"), Some("incomplete PNG"));
    }

    #[test]
    fn the_sanitize_pass_plans_repairs_for_every_kind_of_refused_block() {
        let thinking = Message::Assistant(AssistantMessage {
            content: vec![
                ContentBlock::Thinking(ThinkingContent {
                    thinking: "weighing".into(),
                    thinking_signature: Some("sig".into()),
                    redacted: None,
                }),
                ContentBlock::ToolCall(ToolCall::new("t1", "read", serde_json::json!({}))),
            ],
            stop_reason: StopReason::ToolUse,
            ..AssistantMessage::default()
        });
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "t1".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("ok\u{1}")],
            ..ToolResultMessage::default()
        });
        let messages = vec![
            user(vec![ContentBlock::text("hi\u{7}"), ContentBlock::text(" ")]),
            thinking,
            result,
        ];
        let plan = repairs(&messages, None);
        let at = |index: usize, block: Option<usize>| plan.iter().find(|r| r.index == index && r.block == block);
        assert_eq!(at(0, Some(0)).map(|r| r.replacement.as_text()), Some(Some("hi")));
        assert!(at(0, Some(1)).is_some_and(|r| r.replacement.as_text().is_some_and(|t| t.contains("text removed"))));
        assert_eq!(at(1, Some(0)).and_then(|r| r.replacement.as_text()), Some("weighing"));
        assert!(at(1, Some(1)).is_none(), "a tool call is kept");
        assert_eq!(at(2, Some(0)).and_then(|r| r.replacement.as_text()), Some("ok"));
    }

    #[test]
    fn a_tool_result_without_a_call_and_one_over_the_limit_are_whole_notes() {
        let big = "x".repeat(TOOL_OUTPUT_LIMIT + 1);
        let orphan = Message::ToolResult(ToolResultMessage {
            tool_call_id: "nobody".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("late")],
            ..ToolResultMessage::default()
        });
        let call = Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::ToolCall(ToolCall::new(
                "c1",
                "read",
                serde_json::json!({}),
            ))],
            ..AssistantMessage::default()
        });
        let huge = Message::ToolResult(ToolResultMessage {
            tool_call_id: "c1".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text(big)],
            ..ToolResultMessage::default()
        });
        let plan = repairs(&[orphan, call, huge], None);
        let reasons: Vec<(usize, &str)> = plan.iter().map(|r| (r.index, r.reason.as_str())).collect();
        assert_eq!(
            reasons,
            [(0, "tool output without a call"), (2, "tool output too large")]
        );
        assert!(plan.iter().all(|r| r.block.is_none()));
    }

    /// A call `t1` and its result with `content`.
    fn called(content: Vec<ContentBlock>) -> [Message; 2] {
        let call = ContentBlock::ToolCall(ToolCall::new("t1", "read", serde_json::json!({})));
        let result = ToolResultMessage {
            tool_call_id: "t1".into(),
            tool_name: "read".into(),
            content,
            ..ToolResultMessage::default()
        };
        [
            AssistantMessage {
                content: vec![call],
                ..AssistantMessage::default()
            }
            .into(),
            Message::ToolResult(result),
        ]
    }

    /// The notes and texts `messages` get, each with its place.
    fn planned(messages: &[Message]) -> Vec<(usize, Option<usize>, String)> {
        let text = |r: &RepairSpec| r.replacement.as_text().unwrap_or_default().to_owned();
        repairs(messages, None)
            .iter()
            .map(|r| (r.index, r.block, text(r)))
            .collect()
    }

    #[test]
    fn a_tool_result_of_exactly_the_limit_stays_and_its_texts_count_together() {
        let half = || ContentBlock::text("x".repeat(TOOL_OUTPUT_LIMIT / 2));
        assert_eq!(planned(&called(vec![half(), half()])), []);
        let too_large = "[tool output removed: the provider refused it: larger than the limit]";
        for extra in ["y", "a longer tail"] {
            assert_eq!(
                planned(&called(vec![half(), half(), ContentBlock::text(extra)])),
                [(1, None, too_large.to_owned())]
            );
        }
    }

    #[test]
    fn a_hooks_message_and_an_empty_thinking_are_repaired_too() {
        let hook = Message::Custom(spidair_types::CustomMessage {
            custom_type: "hook_note".into(),
            content: UserContent::Text("found\u{7} it".into()),
            ..spidair_types::CustomMessage::default()
        });
        let silent = Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::Thinking(ThinkingContent {
                thinking: " ".into(),
                thinking_signature: Some("sig".into()),
                redacted: None,
            })],
            ..AssistantMessage::default()
        });
        assert_eq!(
            planned(&[hook, silent]),
            [
                (0, Some(0), "found it".to_owned()),
                (
                    1,
                    Some(0),
                    "[thinking removed: the provider refused it: empty]".to_owned()
                ),
            ],
            "an empty thinking must not become an empty text, which the API refuses as well"
        );
    }

    /// A GIF whose header says `width` x 1, `len` bytes long.
    fn gif(width: u16, len: usize) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend(width.to_le_bytes());
        bytes.extend([1, 0]);
        bytes.resize(len, 0);
        bytes
    }

    /// The reasons the images `sent` of a user message are replaced for, by position.
    fn image_reasons(sent: &[(&[u8], &str)]) -> Vec<(Option<usize>, String)> {
        let block = |(bytes, mime): &(&[u8], &str)| ContentBlock::image(spidair_image::to_base64(bytes), *mime);
        repairs(&[user(sent.iter().map(block).collect())], None)
            .into_iter()
            .map(|r| (r.block, r.reason))
            .collect()
    }

    #[test]
    fn an_image_at_the_api_limits_stays_and_one_past_them_is_a_note() {
        // 3,750,000 bytes are 5,000,000 characters of base64.
        let sent = [
            gif(8000, 20),
            gif(8001, 20),
            gif(1, 3_750_000),
            gif(1, 3_750_001),
            gif(1, 3_750_300),
        ];
        let sent: Vec<(&[u8], &str)> = sent.iter().map(|bytes| (bytes.as_slice(), "image/gif")).collect();
        let too_large = "larger than the limit".to_owned();
        assert_eq!(
            image_reasons(&sent),
            [
                (Some(1), too_large.clone()),
                (Some(3), too_large.clone()),
                (Some(4), too_large)
            ]
        );
    }

    #[test]
    fn a_webp_is_known_by_both_its_marks() {
        // An extended WebP: the canvas is 2 x 2 (each side less one, in three bytes).
        let mut webp = b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
        webp.extend([1, 0, 0, 1, 0, 0]);
        let sound = b"RIFF\x16\0\0\0WAVEfmt \x10\0\0\0";
        let sent: [(&[u8], &str); 4] = [
            (&webp, "image/webp"),
            (sound, "image/webp"),
            (b"BM plain bitmap bytes", "image/webp"),
            (b"RIFF", "image/webp"),
        ];
        let no_image = "not a supported image".to_owned();
        assert_eq!(
            image_reasons(&sent),
            [
                (Some(1), no_image.clone()),
                (Some(2), no_image.clone()),
                (Some(3), no_image)
            ]
        );
    }
}
