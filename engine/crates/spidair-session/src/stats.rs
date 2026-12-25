//! Session statistics for `/session` (Pi's `getSessionStats`): message and tool counts and token and cost totals of
//! every entry in the file.

use spidair_types::{ContentBlock, Message, Result};

use crate::entry::Entry;
use crate::session::Session;

/// Counts and totals of a session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionStats {
    /// Message entries of any kind.
    pub messages: u64,
    /// User messages.
    pub user: u64,
    /// Assistant messages.
    pub assistant: u64,
    /// Tool calls made by assistant messages.
    pub tool_calls: u64,
    /// Tool result messages.
    pub tool_results: u64,
    /// Uncached input tokens.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read: u64,
    /// Input tokens written to the prompt cache.
    pub cache_write: u64,
    /// All tokens, as the usage reports them.
    pub total_tokens: u64,
    /// Dollar cost.
    pub cost: f64,
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

impl Session {
    /// The statistics of every entry in the file.
    pub fn stats(&self) -> Result<SessionStats> {
        let mut stats = SessionStats::default();
        for entry in self.entries()? {
            let Entry::Message(entry) = entry else {
                continue;
            };
            stats.messages += 1;
            match &entry.message {
                Message::User(_) => stats.user += 1,
                Message::ToolResult(_) => stats.tool_results += 1,
                Message::Assistant(a) => {
                    stats.assistant += 1;
                    stats.tool_calls += count(
                        a.content
                            .iter()
                            .filter(|b| matches!(b, ContentBlock::ToolCall(_)))
                            .count(),
                    );
                    let u = &a.usage;
                    stats.input += u.input;
                    stats.output += u.output;
                    stats.cache_read += u.cache_read;
                    stats.cache_write += u.cache_write;
                    stats.total_tokens += u.total_tokens;
                    stats.cost += u.cost.total;
                }
                _ => {}
            }
        }
        Ok(stats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spidair_types::{AssistantMessage, Cost, Message, ToolCall, ToolResultMessage, Usage, UserMessage};

    #[test]
    fn an_empty_session_has_no_counts() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::create(dir.path(), dir.path()).unwrap();
        assert_eq!(session.stats().unwrap(), SessionStats::default());
    }

    #[test]
    fn user_messages_are_counted() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("a"))).unwrap();
        session.set_session_name("x").unwrap();
        let stats = session.stats().unwrap();
        assert_eq!((stats.messages, stats.user, stats.assistant), (1, 1, 0));
    }

    fn assistant_with_calls(calls: &[&str], usage: Usage) -> Message {
        let content = calls
            .iter()
            .map(|id| ContentBlock::ToolCall(ToolCall::new(*id, "read", json!({}))))
            .collect();
        Message::Assistant(AssistantMessage {
            content,
            usage,
            ..AssistantMessage::default()
        })
    }

    #[test]
    fn tool_calls_tool_results_and_tokens_are_summed_over_the_messages() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Session::create(dir.path(), dir.path()).unwrap();
        session.append_message(Message::User(UserMessage::new("go"))).unwrap();
        let usage = |n: u64, cost: f64| Usage {
            input: n,
            output: 2 * n,
            cache_read: 3 * n,
            cache_write: 4 * n,
            total_tokens: 10 * n,
            cost: Cost {
                total: cost,
                ..Cost::default()
            },
            ..Usage::default()
        };
        session
            .append_message(assistant_with_calls(&["c1", "c2"], usage(1, 0.5)))
            .unwrap();
        session
            .append_message(assistant_with_calls(&["c3"], usage(2, 1.0)))
            .unwrap();
        for id in ["c1", "c2", "c3"] {
            let result = ToolResultMessage {
                tool_call_id: id.to_owned(),
                tool_name: "read".to_owned(),
                ..ToolResultMessage::default()
            };
            session.append_message(Message::ToolResult(result)).unwrap();
        }
        let stats = session.stats().unwrap();
        assert_eq!(
            (
                stats.messages,
                stats.user,
                stats.assistant,
                stats.tool_results,
                stats.tool_calls
            ),
            (6, 1, 2, 3, 3)
        );
        assert_eq!(
            (
                stats.input,
                stats.output,
                stats.cache_read,
                stats.cache_write,
                stats.total_tokens
            ),
            (3, 6, 9, 12, 30)
        );
        assert!((stats.cost - 1.5).abs() < 1e-9, "cost {}", stats.cost);
    }
}
