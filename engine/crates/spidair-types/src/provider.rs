//! The provider contract: one streaming request to a model API.

use std::collections::BTreeMap;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::message::Message;
use crate::model::{Model, ThinkingLevel};
use crate::stream::AssistantEvent;
use crate::tool::ToolDef;

/// Cancels a running request, tool or job (tokio-util's `CancellationToken`).
pub use tokio_util::sync::CancellationToken as CancelToken;

/// Everything one model request needs (Pi's model + context + stream options).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamRequest {
    /// The model to call.
    pub model: Model,
    /// System prompt.
    pub system_prompt: String,
    /// The conversation, already converted for the model ([`crate::convert_to_llm`]).
    pub messages: Vec<Message>,
    /// Tools the model may call.
    pub tools: Vec<ToolDef>,
    /// Reasoning effort.
    pub thinking: ThinkingLevel,
    /// Output token limit (default: the model's).
    pub max_tokens: Option<u64>,
    /// Whether a context overflow of this request is compacted and retried by the caller. Then a provider refuses a request
    /// whose input leaves no room for the answer as an overflow, instead of sending it with a limit of a few tokens; a run
    /// without the recovery sends it as before.
    pub overflow_recovery: bool,
    /// Index in `messages` from which an assistant's usage is from this conversation. The messages before it are the ones a
    /// compaction kept: their usage counts the context from before the compaction, so it is no anchor for the estimate.
    pub anchor_from: usize,
    /// Sampling temperature.
    pub temperature: Option<f64>,
    /// Session id, for prompt caching and session affinity.
    pub session_id: Option<String>,
    /// The mid-conversation tool changes an earlier process of this session declared (see [`ToolLoads`]). Only the
    /// Anthropic provider reads it; the others ignore it.
    pub tool_loads: Option<ToolLoads>,
    /// The longest time this request may wait for a usage window to reset, or for a refusal (403) to pass, before it
    /// fails. `None`: it does not wait, and a delay of more than a minute fails at once. A caller that sets it shows
    /// [`AssistantEvent::Waiting`] to the user.
    pub longest_wait: Option<Duration>,
    /// Extra HTTP headers (added to the model's).
    pub headers: BTreeMap<String, String>,
}

/// The mid-conversation tool changes of a resumed session, from the session file: the tools its earlier processes
/// announced, so the first request of this process places them where the first process did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolLoads {
    /// The session the loads belong to: a provider applies them only to that session, and only when it holds no record
    /// of this conversation yet (a record made since then wins, see `generation`).
    pub session: String,
    /// The tools the session's first request declared, by name (the fixed list): a resumed process declares these, and any
    /// other tool it has at its first request (a bundle its first prompt names) is a change of that request. Empty when the
    /// file has no prompt, which leaves the first request's list as the process sends it.
    pub first: Vec<String>,
    /// The loads, oldest first.
    pub loads: Vec<ToolLoad>,
    /// Which conversation of this process the loads were read for: the host takes a new number each time it replaces the
    /// conversation (`/resume`, `/clone`, `/tree`). A record made for an earlier number is dropped, also when the session is
    /// the same: a tool loaded after the point `/tree` goes back to is no longer part of the conversation.
    pub generation: u64,
    /// The sessions this conversation is a part of, newest first, when the host cut it out of the one shown before: the same
    /// session for `/tree`, the session copied for `/clone` and `/fork`. A record a provider still holds of one of them says
    /// what was sent, which the file cannot: its fixed list stays, and so does each change whose turn is still there. Empty
    /// for any other conversation (`/new`, `/resume`, the start of the process).
    pub part_of: Vec<String>,
}

/// One mid-conversation tool change: the tools it declared and the turn it goes after.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolLoad {
    /// The turn the change goes after: the last user or tool-result turn of the request that recorded it. `None` for a
    /// load that no request of the file followed; the first request of the resumed process records it.
    pub anchor: Option<ToolAnchor>,
    /// The tools the change declared, by name, in declaration order.
    pub names: Vec<String>,
}

/// A turn a tool change can go after, identified by what the turn is: a tool result by the id of the call it answers, a
/// user turn by its time and a digest of its content. Compaction, context edits and notices move a message's index but
/// not its identity, so a change placed by its anchor stays where it was placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolAnchor {
    /// A tool result, by the id of the call it answers.
    Result(String),
    /// A user turn: its time (ms), and a digest of its content so two turns stamped in one millisecond stay apart.
    User {
        /// The turn's time (ms).
        timestamp: u64,
        /// A digest of the turn's content.
        digest: u64,
    },
}

impl ToolAnchor {
    /// The anchor of `message` when it is a turn a change can go after (a user turn or a tool result), else `None`.
    pub fn of(message: &Message) -> Option<Self> {
        match message {
            Message::User(user) => Some(Self::User {
                timestamp: user.timestamp,
                digest: fnv1a(&serde_json::to_vec(&user.content).unwrap_or_default()),
            }),
            Message::ToolResult(result) => Some(Self::Result(result.tool_call_id.clone())),
            _ => None,
        }
    }

    /// The turns of `messages` a change can go after, in order, each with its index in `messages`.
    pub fn turns(messages: &[Message]) -> Vec<(usize, Self)> {
        messages
            .iter()
            .enumerate()
            .filter_map(|(index, message)| Self::of(message).map(|anchor| (index, anchor)))
            .collect()
    }
}

/// FNV-1a, 64 bit: the same digest in every process of the same build, which is all an anchor needs (a live record and
/// a resumed one are compared by the build that makes both).
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

impl StreamRequest {
    /// A request for `model` with everything else empty.
    pub fn new(model: Model) -> Self {
        Self {
            model,
            ..Self::default()
        }
    }

    /// The output token limit to send: `max_tokens`, else the model's.
    pub fn effective_max_tokens(&self) -> u64 {
        self.max_tokens.unwrap_or(self.model.max_tokens)
    }
}

/// A model API (Anthropic, OpenAI-compatible, Gemini, ...).
pub trait Provider: Send + Sync {
    /// Starts `req` and returns its events.
    ///
    /// Contract: the stream ends with exactly one `Done` or `Error` event, then the sender is dropped. Failures,
    /// including cancellation through `cancel` (reason `aborted`), are reported as an `Error` event, never by
    /// closing the channel early. Implementations spawn their work on the tokio runtime and return at once.
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{AssistantMessage, ToolResultMessage, UserMessage};
    use crate::stream::AssistantAccumulator;
    use crate::usage::StopReason;

    /// A provider that answers with the last user text.
    struct Parrot;

    impl Provider for Parrot {
        fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
            let (tx, rx) = mpsc::channel(16);
            tokio::spawn(parrot(req, cancel, tx));
            rx
        }
    }

    async fn parrot(req: StreamRequest, cancel: CancelToken, tx: mpsc::Sender<AssistantEvent>) {
        let mut acc = AssistantAccumulator::new(&req.model);
        let text = match req.messages.last() {
            Some(Message::User(u)) => u.content.text(),
            _ => String::new(),
        };
        let events = [
            AssistantEvent::Start,
            AssistantEvent::TextStart { content_index: 0 },
            AssistantEvent::TextDelta {
                content_index: 0,
                delta: text,
            },
            AssistantEvent::TextEnd {
                content_index: 0,
                text_signature: None,
            },
        ];
        for ev in events {
            acc.apply(&ev);
            let _ = tx.send(ev).await;
        }
        let reason = if cancel.is_cancelled() {
            StopReason::Aborted
        } else {
            StopReason::Stop
        };
        let message = Box::new(AssistantMessage {
            stop_reason: reason,
            ..acc.into_message()
        });
        let last = if reason == StopReason::Stop {
            AssistantEvent::Done { reason, message }
        } else {
            AssistantEvent::Error {
                reason,
                message,
                retryable: false,
            }
        };
        let _ = tx.send(last).await;
    }

    fn user_at(timestamp: u64, text: &str) -> Message {
        Message::User(UserMessage {
            timestamp,
            ..UserMessage::new(text)
        })
    }

    #[test]
    fn a_tool_change_goes_after_a_user_turn_or_a_tool_result_and_nothing_else() {
        let result = Message::ToolResult(ToolResultMessage {
            tool_call_id: "call_1".into(),
            ..ToolResultMessage::default()
        });
        let messages = [
            user_at(5, "read a.txt"),
            Message::Assistant(AssistantMessage::default()),
            result,
            user_at(9, "and b.txt"),
        ];
        let turns = ToolAnchor::turns(&messages);
        let at: Vec<usize> = turns.iter().map(|(index, _)| *index).collect();
        assert_eq!(at, [0, 2, 3]);
        assert!(
            matches!(turns[0].1, ToolAnchor::User { timestamp: 5, .. }),
            "{:?}",
            turns[0]
        );
        assert_eq!(turns[1].1, ToolAnchor::Result("call_1".into()));
        // Compaction moves the turns, not their anchors: a resumed session finds its changes by them.
        assert_eq!(
            ToolAnchor::turns(&messages[2..]),
            [(0, turns[1].1.clone()), (1, turns[2].1.clone())]
        );
        assert_eq!(ToolAnchor::of(&messages[1]), None);
    }

    #[test]
    fn user_turns_of_one_millisecond_have_an_anchor_each() {
        // Queued prompts are stamped together; answers to a menu differ in one letter.
        let anchors: Vec<Option<ToolAnchor>> = ('a'..='z')
            .map(|c| ToolAnchor::of(&user_at(5, &format!("option {c}"))))
            .collect();
        for (i, anchor) in anchors.iter().enumerate() {
            assert!(anchor.is_some());
            assert!(
                !anchors[..i].contains(anchor),
                "turn {i} has the anchor of another turn"
            );
        }
    }

    #[tokio::test]
    async fn provider_stream_feeds_an_accumulator() {
        let model = Model {
            id: "m".into(),
            max_tokens: 99,
            ..Model::default()
        };
        let mut req = StreamRequest::new(model);
        assert_eq!(req.effective_max_tokens(), 99);
        req.max_tokens = Some(5);
        assert_eq!(req.effective_max_tokens(), 5);
        req.messages.push(Message::User(UserMessage::new("hello")));
        let provider: Box<dyn Provider> = Box::new(Parrot);
        let mut rx = provider.stream(req.clone(), CancelToken::new());
        let mut acc = AssistantAccumulator::new(&req.model);
        while let Some(ev) = rx.recv().await {
            acc.apply(&ev);
        }
        assert!(acc.is_finished());
        assert_eq!(acc.message().text(), "hello");
        assert_eq!(acc.message().stop_reason, StopReason::Stop);

        let cancel = CancelToken::new();
        cancel.cancel();
        let mut rx = provider.stream(req, cancel);
        let mut last = None;
        while let Some(ev) = rx.recv().await {
            last = Some(ev);
        }
        assert!(matches!(
            last,
            Some(AssistantEvent::Error {
                reason: StopReason::Aborted,
                ..
            })
        ));
    }
}
