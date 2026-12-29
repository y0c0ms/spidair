//! The request effort of a conversation. The effort is fixed for the session by its first request (see
//! `State::request_thinking`), so a conversation keeps the thinking fields its cached prompt was sent with. A model that
//! takes mid-conversation effort carries each reply's level in its own markers (see `fill_levels`); any other model
//! takes a level change only where its request effort can change (see `spidair-rpc`'s `level_refusal`).

use spidair_types::{ContentBlock, Message, Model, ThinkingLevel, supported_thinking_levels};

/// The request effort a conversation was sent with: the thinking level of its last assistant message. `None` when the
/// conversation has no such message (a new session, or one written before the level was recorded).
#[must_use]
pub fn fixed_request_thinking(messages: &[Message]) -> Option<ThinkingLevel> {
    messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.thinking_level.as_deref()?.parse().ok(),
        _ => None,
    })
}

/// The level the tool loop in hand goes on with, when the next request would be at `level` and turn thinking on or off in the
/// middle of it: the one its last answer was sent at. `None` outside such a loop.
pub(crate) fn loop_effort(model: &Model, messages: &[Message], level: ThinkingLevel) -> Option<ThinkingLevel> {
    let last = messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => Some(a),
        _ => None,
    })?;
    let calls = last
        .content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolCall(_)));
    let same_model = last.provider == model.provider && last.model == model.id;
    let sent: ThinkingLevel = last.thinking_level.as_deref()?.parse().ok()?;
    // A model that always thinks has an answer recorded as off sent at its lowest level.
    let has_off = supported_thinking_levels(model).contains(&ThinkingLevel::Off);
    (calls && same_model && has_off && spidair_provider::crosses_off(sent, level)).then_some(sent)
}

/// Gives each assistant message without a recorded level the level of the nearest recorded one before it (the session's
/// effort at that time), else of the nearest one after it (the first request's effort). A message written before levels
/// were recorded then replays the markers it was produced with. The messages are the request's copy: nothing is stored.
pub(crate) fn fill_levels(messages: &mut [Message]) {
    let mut before: Option<String> = None;
    for message in messages.iter_mut() {
        if let Message::Assistant(a) = message {
            match &a.thinking_level {
                Some(level) => before = Some(level.clone()),
                None => a.thinking_level.clone_from(&before),
            }
        }
    }
    let mut after: Option<String> = None;
    for message in messages.iter_mut().rev() {
        if let Message::Assistant(a) = message {
            match &a.thinking_level {
                Some(level) => after = Some(level.clone()),
                None => a.thinking_level.clone_from(&after),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::{AssistantMessage, UserMessage};

    fn user(text: &str) -> Message {
        Message::User(UserMessage::new(text))
    }

    /// A tool loop goes on with the thinking its last answer had: only this model's, only with a call, only when it would be turned
    /// on or off.
    #[test]
    fn only_a_tool_loop_of_this_model_holds_thinking_as_it_is() {
        use ThinkingLevel::{High, Low, Off};
        let model = |id: &str, provider: &str| Model {
            id: id.into(),
            provider: provider.into(),
            reasoning: true,
            ..Model::default()
        };
        let answer = |level: &str, call: bool| {
            let block = ContentBlock::ToolCall(spidair_types::ToolCall::new("c", "read", serde_json::json!({})));
            Message::Assistant(AssistantMessage {
                provider: "p".into(),
                model: "m".into(),
                thinking_level: Some(level.to_owned()),
                content: if call { vec![block] } else { Vec::new() },
                ..AssistantMessage::default()
            })
        };
        let this = model("m", "p");
        let held = |model: &Model, last: Message, level| loop_effort(model, &[last, user("go on")], level);
        assert_eq!(held(&this, answer("off", true), High), Some(Off));
        assert_eq!(held(&this, answer("low", true), Off), Some(Low));
        assert_eq!(held(&this, answer("low", true), High), None, "both think");
        assert_eq!(held(&this, answer("off", false), High), None, "no call");
        assert_eq!(held(&model("other", "p"), answer("off", true), High), None);
        assert_eq!(held(&model("m", "other"), answer("off", true), High), None);
        assert_eq!(loop_effort(&this, &[user("a")], High), None, "nothing was answered");
    }

    #[test]
    fn a_message_without_a_level_takes_the_nearest_recorded_one_before_it_else_the_first_after() {
        let level = |l: Option<&str>| {
            Message::Assistant(AssistantMessage {
                thinking_level: l.map(str::to_owned),
                ..AssistantMessage::default()
            })
        };
        let level_of = |m: &Message| match m {
            Message::Assistant(a) => a.thinking_level.clone(),
            _ => None,
        };
        let mut messages = vec![level(None), user("a"), level(None), level(Some("high")), level(None)];
        fill_levels(&mut messages);
        let levels: Vec<_> = messages.iter().map(level_of).collect();
        assert_eq!(
            levels,
            [
                Some("high".to_owned()),
                None,
                Some("high".to_owned()),
                Some("high".to_owned()),
                Some("high".to_owned()),
            ]
        );
    }

    #[test]
    fn the_request_effort_of_a_conversation_is_its_last_assistant_level() {
        let answer = AssistantMessage {
            thinking_level: Some("high".to_owned()),
            ..AssistantMessage::default()
        };
        let messages = vec![user("a"), Message::Assistant(answer)];
        assert_eq!(fixed_request_thinking(&messages), Some(ThinkingLevel::High));
        assert_eq!(fixed_request_thinking(&[user("a")]), None);
    }
}
