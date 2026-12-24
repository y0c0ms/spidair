//! Streaming events of one model response, and the accumulator that turns them into a message.
//!
//! Mirrors Pi's `AssistantMessageEvent` without the `partial` message on every event: whoever needs the message
//! in progress feeds the events into an [`AssistantAccumulator`]. Providers use the same accumulator to build
//! the final message they send in [`AssistantEvent::Done`].

use serde::{Deserialize, Serialize};

use crate::content::{ContentBlock, TextContent, ThinkingContent, ToolCall};
use crate::message::AssistantMessage;
use crate::model::Model;
use crate::usage::{StopReason, Usage};
use crate::wait::RequestWait;

/// One event of a streaming model response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum AssistantEvent {
    /// The request was refused and waits before it is sent again (see [`StreamRequest::longest_wait`]). Any other event
    /// ends the wait. Sent again when the next try is refused too.
    ///
    /// [`StreamRequest::longest_wait`]: crate::StreamRequest::longest_wait
    Waiting {
        /// Why, and until when.
        wait: RequestWait,
    },
    /// The response started.
    Start,
    /// A text block starts at `content_index`.
    TextStart {
        /// Index of the block in the message content.
        content_index: usize,
    },
    /// More text.
    TextDelta {
        /// Index of the block.
        content_index: usize,
        /// The new text.
        delta: String,
    },
    /// The text block is complete.
    TextEnd {
        /// Index of the block.
        content_index: usize,
        /// Provider signature of the text.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_signature: Option<String>,
    },
    /// A thinking block starts.
    ThinkingStart {
        /// Index of the block.
        content_index: usize,
    },
    /// More reasoning.
    ThinkingDelta {
        /// Index of the block.
        content_index: usize,
        /// The new reasoning text.
        delta: String,
    },
    /// The thinking block is complete.
    ThinkingEnd {
        /// Index of the block.
        content_index: usize,
        /// Signature to send back with the block.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking_signature: Option<String>,
        /// True when the provider redacted the reasoning.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        redacted: Option<bool>,
    },
    /// A tool call starts.
    #[serde(rename = "toolcall_start")]
    ToolCallStart {
        /// Index of the block.
        content_index: usize,
        /// Call id.
        id: String,
        /// Tool name.
        name: String,
    },
    /// More of the tool call's JSON arguments.
    #[serde(rename = "toolcall_delta")]
    ToolCallDelta {
        /// Index of the block.
        content_index: usize,
        /// Raw JSON fragment.
        delta: String,
    },
    /// The tool call is complete, with parsed arguments.
    #[serde(rename = "toolcall_end")]
    ToolCallEnd {
        /// Index of the block.
        content_index: usize,
        /// The full call.
        tool_call: ToolCall,
    },
    /// Usage so far (providers send it when they learn it).
    Usage {
        /// Token counts and cost.
        usage: Usage,
    },
    /// The response finished; `message` is final.
    Done {
        /// `stop`, `length`, `toolUse` or `deferred`.
        reason: StopReason,
        /// The final message.
        message: Box<AssistantMessage>,
    },
    /// The response failed; `message` holds what arrived and its `error_message`.
    Error {
        /// `error` or `aborted`.
        reason: StopReason,
        /// The message so far, with `stop_reason` and `error_message` set.
        message: Box<AssistantMessage>,
        /// True when the same request may succeed later (rate limit, overload, network).
        #[serde(default)]
        retryable: bool,
    },
}

/// Builds an [`AssistantMessage`] from [`AssistantEvent`]s.
///
/// Block events address `content_index`; an index past the end appends a block, an existing index replaces or
/// extends it. Deltas for a block of another kind are ignored.
#[derive(Debug, Clone, Default)]
pub struct AssistantAccumulator {
    message: AssistantMessage,
    /// Raw JSON arguments of tool calls still streaming, by content index.
    tool_args: Vec<(usize, String)>,
    finished: bool,
}

impl AssistantAccumulator {
    /// An empty message for `model`, stamped now.
    pub fn new(model: &Model) -> Self {
        let message = AssistantMessage {
            api: model.api.clone(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            timestamp: crate::ids::now_ms(),
            ..AssistantMessage::default()
        };
        Self::from_message(message)
    }

    /// Continues from `message` (e.g. one built by a provider).
    pub fn from_message(message: AssistantMessage) -> Self {
        Self {
            message,
            tool_args: Vec::new(),
            finished: false,
        }
    }

    /// The message so far (final after `done` / `error`).
    pub fn message(&self) -> &AssistantMessage {
        &self.message
    }

    /// Mutable access, for providers that set ids, usage or stop reasons directly.
    pub fn message_mut(&mut self) -> &mut AssistantMessage {
        &mut self.message
    }

    /// True after a `done` or `error` event.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// The raw JSON received so far for the tool call at `content_index`, while it streams.
    pub fn partial_tool_arguments(&self, content_index: usize) -> Option<&str> {
        self.tool_args
            .iter()
            .find(|(i, _)| *i == content_index)
            .map(|(_, s)| s.as_str())
    }

    /// The message, consuming the accumulator.
    pub fn into_message(self) -> AssistantMessage {
        self.message
    }

    fn put(&mut self, index: usize, block: ContentBlock) {
        match self.message.content.get_mut(index) {
            Some(slot) => *slot = block,
            None => self.message.content.push(block),
        }
    }

    fn text_mut(&mut self, index: usize) -> Option<&mut TextContent> {
        match self.message.content.get_mut(index) {
            Some(ContentBlock::Text(t)) => Some(t),
            _ => None,
        }
    }

    fn thinking_mut(&mut self, index: usize) -> Option<&mut ThinkingContent> {
        match self.message.content.get_mut(index) {
            Some(ContentBlock::Thinking(t)) => Some(t),
            _ => None,
        }
    }

    /// Applies one event.
    pub fn apply(&mut self, event: &AssistantEvent) {
        match event {
            AssistantEvent::Start | AssistantEvent::Waiting { .. } => {}
            AssistantEvent::TextStart { content_index } => self.put(*content_index, ContentBlock::text("")),
            AssistantEvent::TextDelta { content_index, delta } => {
                if let Some(t) = self.text_mut(*content_index) {
                    t.text.push_str(delta);
                }
            }
            AssistantEvent::TextEnd {
                content_index,
                text_signature,
            } => {
                if let (Some(t), Some(sig)) = (self.text_mut(*content_index), text_signature) {
                    t.text_signature = Some(sig.clone());
                }
            }
            AssistantEvent::ThinkingStart { content_index } => {
                self.put(*content_index, ContentBlock::Thinking(ThinkingContent::default()));
            }
            AssistantEvent::ThinkingDelta { content_index, delta } => {
                if let Some(t) = self.thinking_mut(*content_index) {
                    t.thinking.push_str(delta);
                }
            }
            AssistantEvent::ThinkingEnd {
                content_index,
                thinking_signature,
                redacted,
            } => {
                if let Some(t) = self.thinking_mut(*content_index) {
                    t.thinking_signature.clone_from(thinking_signature);
                    t.redacted = *redacted;
                }
            }
            AssistantEvent::ToolCallStart {
                content_index,
                id,
                name,
            } => {
                let call = ToolCall::new(
                    id.clone(),
                    name.clone(),
                    serde_json::Value::Object(serde_json::Map::new()),
                );
                self.put(*content_index, ContentBlock::ToolCall(call));
                self.tool_args.retain(|(i, _)| i != content_index);
                self.tool_args.push((*content_index, String::new()));
            }
            AssistantEvent::ToolCallDelta { content_index, delta } => {
                if let Some((_, buf)) = self.tool_args.iter_mut().find(|(i, _)| i == content_index) {
                    buf.push_str(delta);
                }
            }
            AssistantEvent::ToolCallEnd {
                content_index,
                tool_call,
            } => {
                self.put(*content_index, ContentBlock::ToolCall(tool_call.clone()));
                self.tool_args.retain(|(i, _)| i != content_index);
            }
            AssistantEvent::Usage { usage } => self.message.usage = usage.clone(),
            AssistantEvent::Done { reason, message } | AssistantEvent::Error { reason, message, .. } => {
                self.message = (**message).clone();
                self.message.stop_reason = *reason;
                self.tool_args.clear();
                self.finished = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn model() -> Model {
        Model {
            id: "m1".into(),
            api: "anthropic-messages".into(),
            provider: "anthropic".into(),
            ..Model::default()
        }
    }

    fn stream() -> Vec<AssistantEvent> {
        use AssistantEvent as E;
        vec![
            E::Start,
            E::ThinkingStart { content_index: 0 },
            E::ThinkingDelta {
                content_index: 0,
                delta: "let me ".into(),
            },
            E::ThinkingDelta {
                content_index: 0,
                delta: "look".into(),
            },
            E::ThinkingEnd {
                content_index: 0,
                thinking_signature: Some("sig".into()),
                redacted: None,
            },
            E::TextStart { content_index: 1 },
            E::TextDelta {
                content_index: 1,
                delta: "Reading ".into(),
            },
            E::TextDelta {
                content_index: 1,
                delta: "it.".into(),
            },
            E::TextEnd {
                content_index: 1,
                text_signature: None,
            },
            E::ToolCallStart {
                content_index: 2,
                id: "toolu_1".into(),
                name: "read".into(),
            },
            E::ToolCallDelta {
                content_index: 2,
                delta: "{\"path\":".into(),
            },
            E::ToolCallDelta {
                content_index: 2,
                delta: "\"a.rs\"}".into(),
            },
        ]
    }

    #[test]
    fn accumulator_builds_partial_and_final_message() {
        let mut acc = AssistantAccumulator::new(&model());
        for ev in stream() {
            acc.apply(&ev);
        }
        assert!(!acc.is_finished());
        assert_eq!(acc.partial_tool_arguments(2), Some("{\"path\":\"a.rs\"}"));
        assert_eq!(acc.partial_tool_arguments(1), None);
        let partial = acc.message();
        assert_eq!(
            (partial.api.as_str(), partial.provider.as_str(), partial.model.as_str()),
            ("anthropic-messages", "anthropic", "m1")
        );
        assert_eq!(partial.stop_reason, StopReason::Pending);
        assert_eq!(partial.text(), "Reading it.");
        let call = ToolCall::new("toolu_1", "read", json!({"path": "a.rs"}));
        acc.apply(&AssistantEvent::ToolCallEnd {
            content_index: 2,
            tool_call: call.clone(),
        });
        let usage = Usage {
            input: 10,
            output: 5,
            total_tokens: 15,
            ..Usage::default()
        };
        acc.apply(&AssistantEvent::Usage { usage: usage.clone() });
        assert_eq!(acc.partial_tool_arguments(2), None);
        let m = acc.message();
        assert_eq!(m.usage, usage);
        assert_eq!(
            m.content[0],
            ContentBlock::Thinking(ThinkingContent {
                thinking: "let me look".into(),
                thinking_signature: Some("sig".into()),
                redacted: None
            })
        );
        assert_eq!(m.tool_calls().collect::<Vec<_>>(), [&call]);
        // a provider builds the final message with the same accumulator and sends it in `done`
        let mut fin = acc.clone().into_message();
        fin.stop_reason = StopReason::ToolUse;
        fin.response_id = Some("msg_1".into());
        acc.apply(&AssistantEvent::Done {
            reason: StopReason::ToolUse,
            message: Box::new(fin.clone()),
        });
        assert!(acc.is_finished());
        assert_eq!(acc.into_message(), fin);
    }

    #[test]
    fn error_event_and_mismatched_deltas() {
        let mut acc = AssistantAccumulator::from_message(AssistantMessage::default());
        acc.apply(&AssistantEvent::TextStart { content_index: 0 });
        acc.apply(&AssistantEvent::ThinkingDelta {
            content_index: 0,
            delta: "ignored".into(),
        });
        acc.apply(&AssistantEvent::TextDelta {
            content_index: 5,
            delta: "ignored".into(),
        });
        acc.apply(&AssistantEvent::ToolCallDelta {
            content_index: 0,
            delta: "ignored".into(),
        });
        acc.apply(&AssistantEvent::ThinkingEnd {
            content_index: 0,
            thinking_signature: None,
            redacted: Some(true),
        });
        acc.apply(&AssistantEvent::TextEnd {
            content_index: 0,
            text_signature: Some("ts".into()),
        });
        assert_eq!(
            acc.message().content,
            [ContentBlock::Text(TextContent {
                text: String::new(),
                text_signature: Some("ts".into())
            })]
        );
        acc.message_mut().error_message = Some("boom".into());
        let failed = acc.message().clone();
        acc.apply(&AssistantEvent::Error {
            reason: StopReason::Error,
            message: Box::new(failed),
            retryable: true,
        });
        assert!(acc.is_finished());
        assert_eq!(acc.message().stop_reason, StopReason::Error);
        assert_eq!(acc.message().error_message.as_deref(), Some("boom"));
    }

    #[test]
    fn events_serialise_with_pi_names() {
        let cases = [
            (AssistantEvent::Start, json!({"type": "start"})),
            (
                AssistantEvent::TextDelta {
                    content_index: 1,
                    delta: "x".into(),
                },
                json!({"type": "text_delta", "contentIndex": 1, "delta": "x"}),
            ),
            (
                AssistantEvent::ToolCallStart {
                    content_index: 2,
                    id: "c".into(),
                    name: "n".into(),
                },
                json!({"type": "toolcall_start", "contentIndex": 2, "id": "c", "name": "n"}),
            ),
            (
                AssistantEvent::ToolCallEnd {
                    content_index: 2,
                    tool_call: ToolCall::new("c", "n", json!({})),
                },
                json!({"type": "toolcall_end", "contentIndex": 2, "toolCall": {"id": "c", "name": "n", "arguments": {}}}),
            ),
        ];
        for (ev, want) in cases {
            assert_eq!(serde_json::to_value(&ev).unwrap(), want);
            assert_eq!(serde_json::from_value::<AssistantEvent>(want).unwrap(), ev);
        }
    }
}
