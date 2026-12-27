//! Session repairs: the change to one block of a message that the provider refused, so the session goes on. A repair
//! replaces the block with a text note that says what was removed and why. The session keeps each repair as a `repair`
//! entry, and the context applies it on every build (`spidair_session`), so the request prefix is the same from then on.
//! Only the request the provider refused changes: it had no cached prefix to lose.

use serde::{Deserialize, Serialize};

use crate::content::ContentBlock;
use crate::message::{AssistantMessage, CustomMessage, Message, UserContent, UserMessage};
use crate::usage::StopReason;

/// The `extra` key a failed assistant message keeps its [`Refusal`] under.
pub const REFUSAL_KEY: &str = "refusal";

/// The `extra` key a failed assistant message keeps `true` under when the provider refused the new prompt itself: nothing was
/// changed, and the prompt is kept as a draft for the user to send again.
pub const REFUSED_PROMPT_KEY: &str = "refusedPrompt";

/// The summary a local compaction (step 4 of the self-heal ladder) keeps in place of the history before the new prompt. The
/// full history stays in the session file (a `compaction` entry), so `/tree` still reaches it.
pub const LOCAL_SUMMARY: &str = "[The earlier conversation was summarised locally: the provider refused its content, and no model was asked. The full history is still in the session file (see /tree).]";

/// The words every repair note carries. A block that is a note is never repaired again.
pub const NOTE_MARK: &str = "the provider refused it:";

/// Where the provider refused a request: the index of the message in the request's messages, and the block of that
/// message (`None`: the whole message, the output of a tool result). A provider that can locate the cause records it on
/// the failed assistant message, under [`REFUSAL_KEY`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// Index of the message in the request's messages.
    pub message: usize,
    /// Index of the block in that message's content; `None` for the whole message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<usize>,
}

impl AssistantMessage {
    /// Where the provider refused the request that made this message, when it could tell (see [`Refusal`]).
    #[must_use]
    pub fn refusal(&self) -> Option<Refusal> {
        self.extra
            .get(REFUSAL_KEY)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// Records where the provider refused the request that made this message.
    pub fn set_refusal(&mut self, refusal: &Refusal) {
        if let Ok(value) = serde_json::to_value(refusal) {
            self.extra.insert(REFUSAL_KEY.to_owned(), value);
        }
    }
}

/// Whether `message` is a failed response the provider refused as a request with a 400 (its content, not its limits or
/// its availability: those are 401, 403, 429 and 5xx, which keep their own handling). `error_message` starts with the status
/// (see the provider's `http_failure`).
#[must_use]
pub fn is_content_refusal(message: &AssistantMessage) -> bool {
    message.stop_reason == StopReason::Error && message.error_message.as_deref().is_some_and(|e| e.starts_with("400 "))
}

/// A text note in place of a block that was removed: `[<kind> removed: the provider refused it: <reason>]`.
#[must_use]
pub fn note(kind: &str, reason: &str) -> ContentBlock {
    ContentBlock::text(format!("[{kind} removed: {NOTE_MARK} {reason}]"))
}

/// Whether `block` is a repair note (see [`note`]).
#[must_use]
pub fn is_note(block: &ContentBlock) -> bool {
    block
        .as_text()
        .is_some_and(|text| text.starts_with('[') && text.contains(NOTE_MARK))
}

/// One repair of a batch: the block of the message at `index` in the conversation (`None`: the whole message), the note
/// that takes its place, and why.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairSpec {
    /// Index of the message in the conversation.
    pub index: usize,
    /// Index of the block in the message's content; `None` for the whole message.
    pub block: Option<usize>,
    /// The note that takes the block's place.
    pub replacement: ContentBlock,
    /// Why the block is replaced (kept in the session with the repair).
    pub reason: String,
}

/// The block of `message` at `block` (`None`: the whole message is not one block, so it is `None`).
#[must_use]
pub fn block_of(message: &Message, block: Option<usize>) -> Option<&ContentBlock> {
    let index = block?;
    match message {
        // A background job's result is a custom message: its blocks, images included, are repaired one by one too.
        Message::User(UserMessage { content, .. }) | Message::Custom(CustomMessage { content, .. }) => match content {
            UserContent::Blocks(blocks) => blocks.get(index),
            UserContent::Text(_) => None,
        },
        Message::Assistant(m) => m.content.get(index),
        Message::ToolResult(m) => m.content.get(index),
        _ => None,
    }
}

/// Replaces the block of `message` at `block` with `replacement`; with `block` `None` the whole content of the message is
/// replaced by it. Returns false when the message has no such block (nothing changes then).
pub fn replace_block(message: &mut Message, block: Option<usize>, replacement: ContentBlock) -> bool {
    match (message, block) {
        (Message::ToolResult(m), None) => {
            m.content = vec![replacement];
            true
        }
        (Message::Assistant(m), None) => {
            m.content = vec![replacement];
            true
        }
        (Message::User(m), None) => {
            m.content = UserContent::Blocks(vec![replacement]);
            true
        }
        (Message::Custom(m), None) => {
            m.content = UserContent::Blocks(vec![replacement]);
            true
        }
        (Message::Assistant(m), Some(i)) => swap(&mut m.content, i, replacement),
        (Message::ToolResult(m), Some(i)) => swap(&mut m.content, i, replacement),
        (Message::User(m), Some(i)) => match &mut m.content {
            UserContent::Blocks(blocks) => swap(blocks, i, replacement),
            UserContent::Text(_) if i == 0 => {
                m.content = UserContent::Blocks(vec![replacement]);
                true
            }
            UserContent::Text(_) => false,
        },
        (Message::Custom(m), Some(i)) => match &mut m.content {
            UserContent::Blocks(blocks) => swap(blocks, i, replacement),
            UserContent::Text(_) if i == 0 => {
                m.content = UserContent::Blocks(vec![replacement]);
                true
            }
            UserContent::Text(_) => false,
        },
        _ => false,
    }
}

fn swap(blocks: &mut [ContentBlock], index: usize, replacement: ContentBlock) -> bool {
    match blocks.get_mut(index) {
        Some(slot) => {
            *slot = replacement;
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{CustomMessage, ToolResultMessage, UserMessage};

    #[test]
    fn a_block_of_a_job_result_is_found_as_it_is_replaced() {
        let custom = Message::Custom(CustomMessage {
            content: UserContent::Blocks(vec![ContentBlock::text("done"), ContentBlock::image("!!", "image/png")]),
            ..CustomMessage::default()
        });
        assert_eq!(
            block_of(&custom, Some(1)),
            Some(&ContentBlock::image("!!", "image/png"))
        );
        assert_eq!(block_of(&custom, Some(2)), None);
    }

    #[test]
    fn a_note_names_what_was_removed_and_why_and_is_recognised_as_one() {
        let n = note("image", "invalid base64");
        assert_eq!(
            n.as_text(),
            Some("[image removed: the provider refused it: invalid base64]")
        );
        assert!(is_note(&n));
        assert!(!is_note(&ContentBlock::text("the provider refused it: in a reply")));
    }

    #[test]
    fn a_refusal_round_trips_through_the_failed_message_and_a_failed_400_is_a_content_refusal() {
        let mut failed = AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some("400 {\"error\":{\"message\":\"messages.3.content.0\"}}".into()),
            ..AssistantMessage::default()
        };
        assert!(is_content_refusal(&failed));
        assert_eq!(failed.refusal(), None);
        failed.set_refusal(&Refusal {
            message: 3,
            block: Some(0),
        });
        assert_eq!(
            failed.refusal(),
            Some(Refusal {
                message: 3,
                block: Some(0)
            })
        );
        failed.error_message = Some("429 slow down".into());
        assert!(!is_content_refusal(&failed), "a 429 keeps its own handling");
        failed.error_message = Some("500 boom".into());
        assert!(!is_content_refusal(&failed), "a 5xx keeps its own handling");
    }

    #[test]
    fn a_block_is_replaced_in_place_and_a_missing_block_changes_nothing() {
        let mut user = Message::User(UserMessage::new(vec![
            ContentBlock::text("look"),
            ContentBlock::image("AAAA", "image/png"),
        ]));
        assert!(replace_block(&mut user, Some(1), note("image", "bad")));
        let Message::User(u) = &user else { panic!() };
        assert_eq!(
            u.content.to_blocks()[1].as_text(),
            Some("[image removed: the provider refused it: bad]")
        );
        assert!(!replace_block(&mut user, Some(5), note("image", "bad")));
    }

    #[test]
    fn a_tool_result_is_replaced_whole_or_by_block() {
        let result = ToolResultMessage {
            tool_call_id: "c".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::text("a"), ContentBlock::image("AAAA", "image/png")],
            ..ToolResultMessage::default()
        };
        let mut whole = Message::ToolResult(result.clone());
        assert!(replace_block(&mut whole, None, note("output", "too large")));
        let Message::ToolResult(r) = &whole else { panic!() };
        assert_eq!(r.content.len(), 1);
        assert!(is_note(&r.content[0]));
        let mut one = Message::ToolResult(result);
        assert!(replace_block(&mut one, Some(1), note("image", "bad")));
        assert_eq!(block_of(&one, Some(0)).and_then(ContentBlock::as_text), Some("a"));
    }

    /// The two blocks of each kind of message that holds blocks: a user's, a hook's, an answer and a tool output.
    fn with_two_blocks() -> [Message; 4] {
        let blocks = || vec![ContentBlock::text("first"), ContentBlock::text("second")];
        [
            Message::User(UserMessage::new(blocks())),
            hook(UserContent::Blocks(blocks())),
            Message::Assistant(AssistantMessage {
                content: blocks(),
                ..AssistantMessage::default()
            }),
            Message::ToolResult(ToolResultMessage {
                content: blocks(),
                ..ToolResultMessage::default()
            }),
        ]
    }

    fn hook(content: UserContent) -> Message {
        Message::Custom(CustomMessage {
            custom_type: "hook_note".into(),
            content,
            ..CustomMessage::default()
        })
    }

    /// The text of each block of `message`.
    fn texts(message: &Message) -> Vec<String> {
        let blocks = match message {
            Message::User(m) => m.content.to_blocks(),
            Message::Custom(m) => m.content.to_blocks(),
            Message::Assistant(m) => m.content.clone(),
            Message::ToolResult(m) => m.content.clone(),
            other => panic!("no blocks: {other:?}"),
        };
        blocks
            .iter()
            .map(|b| b.as_text().unwrap_or_default().to_owned())
            .collect()
    }

    const NOTE: &str = "[text removed: the provider refused it: bad]";

    #[test]
    fn a_repair_changes_its_block_of_any_kind_of_message_and_no_other() {
        for original in with_two_blocks() {
            let role = original.role().to_owned();
            let mut message = original.clone();
            assert!(replace_block(&mut message, Some(1), note("text", "bad")), "{role}");
            assert_eq!(texts(&message), ["first", NOTE], "{role}");
            let mut message = original.clone();
            assert!(!replace_block(&mut message, Some(2), note("text", "bad")), "{role}");
            assert_eq!(message, original, "{role}: there is no such block");
            let mut message = original;
            assert!(replace_block(&mut message, None, note("text", "bad")), "{role}");
            assert_eq!(texts(&message), [NOTE], "{role}: the whole message");
        }
    }

    #[test]
    fn a_plain_text_is_the_one_block_of_its_message() {
        for original in [
            // As a session of another program holds it: one string, not blocks (`UserMessage::new` makes blocks).
            Message::User(UserMessage {
                content: UserContent::Text("typed".into()),
                ..UserMessage::new("")
            }),
            hook(UserContent::Text("found".into())),
        ] {
            let mut message = original.clone();
            assert!(!replace_block(&mut message, Some(1), note("text", "bad")));
            assert_eq!(message, original);
            assert!(replace_block(&mut message, Some(0), note("text", "bad")));
            assert_eq!(texts(&message), [NOTE]);
        }
    }

    #[test]
    fn a_named_block_is_found_in_a_prompt_an_answer_and_a_tool_output() {
        let [user, _, answer, output] = with_two_blocks();
        for message in [user, answer, output] {
            let text = |block| block_of(&message, block).and_then(ContentBlock::as_text);
            assert_eq!(
                (text(Some(0)), text(Some(1)), text(Some(2))),
                (Some("first"), Some("second"), None),
                "{}",
                message.role()
            );
            assert_eq!(text(None), None, "the whole message is no block");
        }
    }
}
