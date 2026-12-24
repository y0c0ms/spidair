//! The request effort a resumed conversation keeps: the level its last request was sent with, as long as the prompt that
//! request cached is still the one the next request sends (`spidair_agent::Agent::set_request_thinking`).

use spidair_session::{AfterReply, Context};
use spidair_types::{Message, Model, ThinkingLevel};

/// The effort the requests of `context` are fixed at on `model`; `None` when nothing of the conversation is cached for it,
/// so the next request takes the chosen level:
/// - no reply yet, or a compaction after the last one (`after`): the replies it kept are from before the rewrite;
/// - the last reply is another model's: the session switched, and a new model starts its own cache.
///
/// A level changed after the last reply was accepted then (free on this model, or the operator chose to pay for it): the
/// next request sends that level, not the one of the last reply.
pub(crate) fn resumed_effort(context: &Context, after: AfterReply, model: &Model) -> Option<ThinkingLevel> {
    if after.compacted {
        return None;
    }
    let last = context.messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => Some(a),
        _ => None,
    })?;
    if last.provider != model.provider || last.model != model.id {
        return None;
    }
    let sent = spidair_agent::fixed_request_thinking(&context.messages)?;
    let chosen = context.thinking_level.as_deref().and_then(|level| level.parse().ok());
    let level = if after.level_changed {
        chosen.unwrap_or(sent)
    } else {
        sent
    };
    Some(spidair_rpc::sent_level(model, level))
}

#[cfg(test)]
mod tests {
    use spidair_types::{AssistantMessage, UserMessage};

    use super::*;

    fn model(id: &str) -> Model {
        Model {
            provider: "p".into(),
            id: id.into(),
            reasoning: true,
            ..Model::default()
        }
    }

    /// A conversation whose last reply is `id`'s, sent at `sent`, with `chosen` as the session's level.
    fn context(id: &str, sent: &str, chosen: &str) -> Context {
        Context {
            messages: vec![
                Message::User(UserMessage::new("a")),
                Message::Assistant(AssistantMessage {
                    provider: "p".into(),
                    model: id.into(),
                    thinking_level: Some(sent.into()),
                    ..AssistantMessage::default()
                }),
            ],
            thinking_level: Some(chosen.into()),
            model: None,
        }
    }

    const NOTHING: AfterReply = AfterReply {
        compacted: false,
        level_changed: false,
    };

    #[test]
    fn the_effort_of_the_last_reply_holds_only_for_its_model_and_until_a_compaction() {
        let sent = context("a", "low", "high");
        assert_eq!(
            resumed_effort(&sent, NOTHING, &model("a")),
            Some(ThinkingLevel::Low),
            "the cached prompt was sent at low"
        );
        assert_eq!(
            resumed_effort(&sent, NOTHING, &model("b")),
            None,
            "another model has no cache of it"
        );
        let compacted = AfterReply {
            compacted: true,
            ..NOTHING
        };
        assert_eq!(
            resumed_effort(&sent, compacted, &model("a")),
            None,
            "the kept reply is old"
        );
        let empty = Context {
            messages: Vec::new(),
            thinking_level: None,
            model: None,
        };
        assert_eq!(resumed_effort(&empty, NOTHING, &model("a")), None);
    }

    #[test]
    fn a_level_changed_after_the_last_reply_is_the_one_the_next_request_sends() {
        let changed = AfterReply {
            level_changed: true,
            ..NOTHING
        };
        assert_eq!(
            resumed_effort(&context("a", "high", "low"), changed, &model("a")),
            Some(ThinkingLevel::Low)
        );
    }

    #[test]
    fn a_reply_recorded_as_off_on_a_model_that_always_thinks_was_sent_at_its_lowest_level() {
        let mut always = model("a");
        always.thinking_level_map = Some([("off".to_owned(), None), ("minimal".to_owned(), None)].into());
        assert_eq!(
            resumed_effort(&context("a", "off", "off"), NOTHING, &always),
            Some(ThinkingLevel::Low)
        );
    }
}
