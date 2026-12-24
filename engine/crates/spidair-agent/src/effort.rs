//! The request effort of a conversation. The effort is fixed for the session by its first request (see
//! `State::request_thinking`), so a conversation keeps the thinking fields its cached prompt was sent with. A model that
//! takes mid-conversation effort carries each reply's level in its own markers (see `fill_levels`); any other model
//! takes a level change only where its request effort can change (see `spidair-rpc`'s `fixed_effort_refusal`).

use spidair_types::{Message, ThinkingLevel};

/// The request effort a conversation was sent with: the thinking level of its last assistant message. `None` when the
/// conversation has no such message (a new session, or one written before the level was recorded).
#[must_use]
pub fn fixed_request_thinking(messages: &[Message]) -> Option<ThinkingLevel> {
    messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => a.thinking_level.as_deref()?.parse().ok(),
        _ => None,
    })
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
