//! Reports of the session: `get_state`, `get_messages`, `get_session_stats` and `get_last_assistant_text`.

use serde_json::json;
use spidair_types::{ContentBlock, Message, StopReason, Usage};

use super::Context;
use super::to_json;

/// `get_state` (Pi's `RpcSessionState`). Queue modes are what the engine does: steering messages are all delivered
/// at once, follow-ups one per run. `pendingMessageCount` is 0 because the agent does not report queued messages.
pub(crate) fn get_state(cx: &Context, id: Option<&str>) {
    let cfg = cx.agent.config();
    let info = cx.info();
    let mut data = json!({
        "model": to_json(&cfg.model),
        "thinkingLevel": cfg.thinking.as_str(),
        "isStreaming": !cx.agent.is_idle(),
        "isCompacting": cx.compacting.is_running(),
        "steeringMode": "all",
        "followUpMode": "one-at-a-time",
        "sessionId": info.session_id,
        "autoCompactionEnabled": cfg.compaction.as_ref().is_some_and(|c| c.threshold(&cfg.model).is_some()),
        "messageCount": cx.agent.messages().len(),
        "pendingMessageCount": 0,
    });
    if let Some(file) = &info.session_file {
        data["sessionFile"] = json!(file.to_string_lossy());
    }
    if let Some(name) = &info.session_name {
        data["sessionName"] = json!(name);
    }
    cx.ok(id, "get_state", Some(data));
}

/// `get_messages`: the conversation, as the messages serialise (Pi's `AgentMessage` shapes).
pub(crate) fn get_messages(cx: &Context, id: Option<&str>) {
    let messages = cx.agent.messages();
    cx.ok(id, "get_messages", Some(json!({"messages": to_json(&messages)})));
}

/// `get_session_stats` (Pi's `SessionStats`). Counts and token totals come from the messages of the session (of the
/// conversation, when the host keeps no session); `cost` is the sum of the assistant (and tool result) costs.
/// `contextUsage` is omitted: the engine has no context estimate.
pub(crate) async fn session_stats(cx: &Context, id: Option<&str>) {
    let history = cx.host.session_history().await;
    let stats = stats_of(&history.unwrap_or_else(|| cx.agent.messages()));
    let mut data = json!({
        "sessionId": cx.info().session_id,
        "userMessages": stats.user,
        "assistantMessages": stats.assistant,
        "toolCalls": stats.tool_calls,
        "toolResults": stats.tool_results,
        "totalMessages": stats.total,
        "tokens": {
            "input": stats.usage.input,
            "output": stats.usage.output,
            "cacheRead": stats.usage.cache_read,
            "cacheWrite": stats.usage.cache_write,
            "total": stats.usage.input + stats.usage.output + stats.usage.cache_read + stats.usage.cache_write,
        },
        "cost": stats.usage.cost.total,
    });
    if let Some(file) = &cx.info().session_file {
        data["sessionFile"] = json!(file.to_string_lossy());
    }
    cx.ok(id, "get_session_stats", Some(data));
}

/// `get_last_assistant_text`: the text of the last assistant reply that ended normally or has text (Pi skips the
/// replies of aborted or failed turns that have none); `null` when there is none.
pub(crate) fn last_assistant_text(cx: &Context, id: Option<&str>) {
    let text = last_text(&cx.agent.messages());
    cx.ok(id, "get_last_assistant_text", Some(json!({"text": text})));
}

/// The text of the last assistant message Pi would report, trimmed; `None` when empty.
fn last_text(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) => {
                let text = a
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.text.as_str()),
                        _ => None,
                    })
                    .collect::<String>();
                let has_text = a
                    .content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Text(t) if !t.text.trim().is_empty()));
                (a.stop_reason == StopReason::Stop || has_text).then_some(text)
            }
            _ => None,
        })
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// Message counts and usage totals of a conversation.
#[derive(Default)]
struct Stats {
    user: u64,
    assistant: u64,
    tool_calls: u64,
    tool_results: u64,
    total: u64,
    usage: Usage,
}

/// Pi counts the messages of the session file: user, assistant, tool result and bash messages. Custom,
/// branch-summary and compaction messages are not counted.
fn stats_of(messages: &[Message]) -> Stats {
    let mut stats = Stats::default();
    for message in messages {
        match message {
            Message::User(_) => {
                stats.user += 1;
                stats.total += 1;
            }
            Message::Assistant(a) => {
                stats.assistant += 1;
                stats.total += 1;
                stats.tool_calls += u64::try_from(a.tool_calls().count()).unwrap_or(u64::MAX);
                stats.usage.add(&a.usage);
            }
            Message::ToolResult(t) => {
                stats.tool_results += 1;
                stats.total += 1;
                if let Some(usage) = t
                    .extra
                    .get("usage")
                    .and_then(|u| serde_json::from_value::<Usage>(u.clone()).ok())
                {
                    stats.usage.add(&usage);
                }
            }
            Message::BashExecution(_) => stats.total += 1,
            _ => {}
        }
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::{
        AssistantMessage, BashExecutionMessage, TextContent, ToolCall, ToolResultMessage, UserMessage,
    };

    fn assistant(stop: StopReason, blocks: Vec<ContentBlock>) -> Message {
        Message::Assistant(AssistantMessage {
            content: blocks,
            stop_reason: stop,
            ..Default::default()
        })
    }

    fn text(t: &str) -> ContentBlock {
        ContentBlock::Text(TextContent {
            text: t.into(),
            text_signature: None,
        })
    }

    #[test]
    fn last_text_joins_text_blocks_and_trims() {
        let m = [assistant(StopReason::Stop, vec![text(" a"), text("b ")])];
        assert_eq!(last_text(&m).as_deref(), Some("ab"));
    }

    #[test]
    fn last_text_skips_aborted_replies_without_text() {
        let m = [
            assistant(StopReason::Stop, vec![text("kept")]),
            assistant(StopReason::Aborted, vec![]),
        ];
        assert_eq!(last_text(&m).as_deref(), Some("kept"));
    }

    #[test]
    fn last_text_is_none_when_empty() {
        assert_eq!(last_text(&[]), None);
        assert_eq!(last_text(&[assistant(StopReason::Stop, vec![text("  ")])]), None);
    }

    #[test]
    fn last_text_takes_what_an_aborted_reply_had_said() {
        let m = [
            assistant(StopReason::Stop, vec![text("before")]),
            assistant(StopReason::Aborted, vec![text("half an answ")]),
        ];
        assert_eq!(last_text(&m).as_deref(), Some("half an answ"));
    }

    #[test]
    fn stats_count_the_messages_and_add_up_what_replies_and_tools_cost() {
        let call = |id: &str| ContentBlock::ToolCall(ToolCall::new(id, "bash", json!({})));
        let used = |input: u64| Usage {
            input,
            ..Usage::default()
        };
        let reply = |blocks: Vec<ContentBlock>, input: u64| {
            Message::Assistant(AssistantMessage {
                content: blocks,
                usage: used(input),
                ..Default::default()
            })
        };
        // A tool that asked a model itself reports what that cost.
        let mut paid = ToolResultMessage::default();
        paid.extra.insert("usage".into(), json!(used(5)));
        let stats = stats_of(&[
            Message::User(UserMessage::new("go")),
            reply(vec![call("a"), call("b")], 100),
            Message::ToolResult(paid),
            Message::ToolResult(ToolResultMessage::default()),
            Message::BashExecution(BashExecutionMessage::default()),
            reply(vec![call("c")], 20),
            Message::ToolResult(ToolResultMessage::default()),
        ]);
        assert_eq!((stats.user, stats.assistant), (1, 2));
        assert_eq!((stats.tool_calls, stats.tool_results), (3, 3));
        assert_eq!(stats.total, 7);
        assert_eq!(stats.usage.input, 125);
    }
}
