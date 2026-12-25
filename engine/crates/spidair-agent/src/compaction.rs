//! Compaction hook: when the agent shrinks its conversation (automatically when idle over a threshold, or by
//! [`crate::Agent::compact`]). The host implements [`Compaction`]: it writes the entry and returns the replacement.

use spidair_types::{BoxFuture, CancelToken, Message, Model, Result, StopReason};

/// The result of one compaction.
#[derive(Debug, Clone)]
pub struct CompactOutcome {
    /// The replacement conversation the agent continues with.
    pub messages: Vec<Message>,
    /// The summary that stands in for the compacted messages.
    pub summary: String,
    /// Context tokens before the compaction (see [`context_tokens`]).
    pub tokens_before: u64,
    /// Id of the first session entry kept verbatim after the summary, when the host tracks entry ids.
    pub first_kept_entry_id: Option<String>,
}

/// Shrinks a conversation. Implemented by the host (the session owns the persisted entries).
pub trait Compaction: Send + Sync {
    /// Token count above which the agent auto-compacts when idle, for this model. None = never auto.
    fn threshold(&self, model: &Model) -> Option<u64>;
    /// Persist one compaction (the host writes the Pi-format entry) and return the replacement context.
    fn compact<'a>(&'a self, messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>>;
    /// Whether the agent checks the threshold after every model response, not only after a response with no tool
    /// calls (Pi checks after each response and before each request). False: the check runs when the run ends.
    fn checks_each_response(&self) -> bool {
        false
    }
    /// The count the threshold is compared with, for the conversation `messages`. Default: [`context_tokens`].
    fn tokens(&self, messages: &[Message]) -> u64 {
        context_tokens(messages)
    }
    /// Whether a request that overflowed the context window is compacted and sent again once, for `model` (Pi's overflow
    /// recovery). True by default; a host turns it off for the models its settings name.
    fn overflow_retry(&self, _model: &Model) -> bool {
        true
    }
    /// Whether the overflow retry's compaction always finds a cut in the run's conversation (the headless guard's does).
    /// Then a request whose input leaves no room for an answer is refused as an overflow, so the retry is the one that
    /// runs (see `StreamRequest::overflow_recovery`); otherwise it is sent as before. False by default.
    fn recovers_overflow(&self) -> bool {
        false
    }
}

/// Context tokens of a conversation: the usage of its last assistant message (input + output + cache read + cache
/// write). A response that failed or was aborted before it reported any usage says nothing about the size and is passed
/// over. 0 when there is no other assistant message.
pub fn context_tokens(messages: &[Message]) -> u64 {
    messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) => {
                let u = &a.usage;
                let total = u.input + u.output + u.cache_read + u.cache_write;
                let unreported = total == 0 && matches!(a.stop_reason, StopReason::Error | StopReason::Aborted);
                (!unreported).then_some(total)
            }
            _ => None,
        })
        .unwrap_or(0)
}
