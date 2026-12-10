//! The provider contract: one streaming request to a model API.

use std::collections::BTreeMap;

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
    /// Sampling temperature.
    pub temperature: Option<f64>,
    /// Session id, for prompt caching and session affinity.
    pub session_id: Option<String>,
    /// Extra HTTP headers (added to the model's).
    pub headers: BTreeMap<String, String>,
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
    use crate::message::AssistantMessage;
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
        req.messages
            .push(Message::User(crate::message::UserMessage::new("hello")));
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
