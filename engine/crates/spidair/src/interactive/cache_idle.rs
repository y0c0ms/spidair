//! The cache question before a prompt that follows a long idle period (Node's cache-control `expiry`, `ask before
//! resend`): when the provider's cache has expired and the context is large, the operator is asked whether to compact
//! first. Interactive only. Decided by [`step`]; the question's text and the rule's numbers are `spidair_provider`'s.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use spidair_loop::AWAY_STATUS;
use spidair_provider::{bills_input, cache_ttl, expiry_question, rewrite_cost, should_ask_before_resend};
use spidair_types::{Message, Model};

use super::money_question::{Answer, ask, compact_alone};
use super::predicted_bust;
use super::{Controls, lock_state};
use crate::cache_notice::ask_after_idle_enabled;
use crate::config::Env;
use crate::ext_host::log_line;

/// The answers of the question, in the order the dialog shows them.
const CHOICES: [&str; 3] = [
    "Send as is",
    "Compact first, then send",
    "Cancel (keep the prompt in the editor)",
];

/// The answers when a program's message raised the question.
const PROGRAM_CHOICES: [&str; 3] = [
    "Send as is",
    "Compact first, then send",
    "Not now (it goes with my next message)",
];

/// What the prompt does, as decided from the state before it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Send it: no question applies.
    Send,
    /// Send it, and record the idle period in `spidair.log` (away mode: nobody can answer).
    Log,
    /// Compact first: nobody is there to be asked.
    Compact,
    /// Ask the operator first.
    Ask,
}

/// The facts [`step`] decides on.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per condition of the rule, read by name"
)]
pub(crate) struct PromptFacts {
    /// Time since the last model response ended.
    pub(crate) idle: Duration,
    /// The provider cache's lifetime (`cache_ttl` of the config's retention).
    pub(crate) ttl: Duration,
    /// The context of the last response, in tokens.
    pub(crate) context_tokens: u64,
    /// Whether the active model bills its input (a free local model reprocesses at no cost).
    pub(crate) billed: bool,
    /// A run is active: the prompt is queued, not sent now, so no question.
    pub(crate) queued: bool,
    pub(crate) away: bool,
    /// No key was pressed for a while (see `money_question::Attendance`).
    pub(crate) nobody: bool,
    /// `cache-control.askAfterIdle`.
    pub(crate) enabled: bool,
    /// A question (or a log line) was already made for this idle period.
    pub(crate) asked: bool,
}

/// The decision for a prompt: ask only when the cache has expired, the context is large enough for the re-send to
/// matter, the model bills its input, and no question was made for this idle period yet. With nobody there it is compacted
/// first, also when a question was made: the operator who cancelled it did not agree to a later send as it is.
pub(crate) fn step(i: &PromptFacts) -> Step {
    if !i.enabled || !i.billed || i.queued || !should_ask_before_resend(i.idle, i.ttl, i.context_tokens) {
        return Step::Send;
    }
    match (i.away, i.nobody, i.asked) {
        (false, true, _) => Step::Compact,
        (_, _, true) => Step::Send,
        (true, _, false) => Step::Log,
        (false, false, false) => Step::Ask,
    }
}

/// When the cached prompt was last read (Unix ms) and its size, from the last answered request in `messages` (a failed one
/// did not read the cache, so it did not keep it alive either): its usage total, or an estimate of the conversation when that
/// response reported none. A later reply that was stopped or cut after its first content has no usage on some wires (chat
/// completions report it at the end), but the provider had read the prompt: the time is that reply's. After a compaction only a response after it counts:
/// the kept messages' usage is from before the compaction, and the compacted context has no warm cache, so there is
/// nothing to lose (`None`, the size unknown until the next answer).
pub(super) fn last_response(messages: &[Message]) -> Option<(u64, u64)> {
    let compacted_at = messages.iter().rev().find_map(|m| match m {
        Message::CompactionSummary(s) => Some(s.timestamp),
        _ => None,
    });
    let a = predicted_bust::last_answered(messages)?;
    if compacted_at.is_some_and(|t| a.timestamp <= t) {
        return None;
    }
    let tokens = if a.usage.total_tokens > 0 {
        a.usage.total_tokens
    } else {
        let text = serde_json::to_string(messages).unwrap_or_default();
        u64::try_from(spidair_compact::estimate_tokens(&text)).unwrap_or(u64::MAX)
    };
    let read_at = messages.iter().rev().find_map(|m| match m {
        Message::Assistant(reply) if !reply.content.is_empty() => Some(reply.timestamp),
        _ => None,
    });
    Some((read_at.map_or(a.timestamp, |t| t.max(a.timestamp)), tokens))
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// Whether away mode is on: its status line is set (the away extension sets it while away, see `away`).
pub(super) fn away_on(controls: &Controls) -> bool {
    controls
        .ext
        .statuses
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(AWAY_STATUS)
        .is_some_and(Option::is_some)
}

/// Runs the cache question before a prompt is sent: the operator's, or a program's message (`program`). `false` when it is
/// not to be sent now (see `money_question::keep_unsent`). A compaction chosen here runs before the send.
pub(super) async fn before_prompt(controls: &Controls, program: Option<&str>) -> bool {
    if !predicted_bust::before_resumed_prompt(controls, program.is_some()).await {
        return false;
    }
    let Some((timestamp, context_tokens)) = last_response(&controls.agent.messages()) else {
        return true;
    };
    let model: Model = controls.agent.config().model.clone();
    let long_retention = controls.long_retention();
    let ttl = cache_ttl(long_retention);
    let idle = Duration::from_millis(now_ms().saturating_sub(timestamp));
    let asked = lock_state(&controls.state).idle_asked == Some(timestamp);
    let facts = PromptFacts {
        idle,
        ttl,
        context_tokens,
        billed: bills_input(&model),
        queued: !controls.agent.is_idle(),
        away: away_on(controls),
        nobody: controls.attendance.nobody(),
        enabled: ask_after_idle_enabled(&Env::process()),
        asked,
    };
    let expired = || {
        let cost = rewrite_cost(&model, context_tokens, long_retention);
        expiry_question(idle, ttl, context_tokens, cost)
    };
    match step(&facts) {
        Step::Send => true,
        Step::Log => {
            lock_state(&controls.state).idle_asked = Some(timestamp);
            log_line(&format!(
                "cache expired after {} min idle (about {context_tokens} tokens re-sent): sent without a question, away mode",
                idle.as_secs() / 60
            ));
            true
        }
        Step::Compact => compact_alone(controls, &expired(), context_tokens).await,
        Step::Ask => {
            let (question, choices) = match program {
                // The operator did not send anything: the question says what did.
                Some(text) => (
                    format!("A program's message waits: {}\n{}", first_words(text), expired()),
                    &PROGRAM_CHOICES,
                ),
                None => (expired(), &CHOICES),
            };
            let answer = ask(controls, &question, choices, "it compacts first by itself").await;
            if answer != Answer::Nobody {
                lock_state(&controls.state).idle_asked = Some(timestamp);
            }
            match answer {
                Answer::Choice(0) => true,
                Answer::Choice(1) => controls.compact().await,
                Answer::Choice(_) | Answer::Cancelled => false,
                Answer::Nobody => compact_alone(controls, &expired(), context_tokens).await,
            }
        }
    }
}

/// The start of a program's message, for the question about it.
fn first_words(text: &str) -> String {
    const MOST: usize = 100;
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() <= MOST {
        return line.to_owned();
    }
    let start: String = line.chars().take(MOST).collect();
    format!("{}\u{2026}", start.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_tui::app::UiRequest;

    const MIN: u64 = 60;

    fn idle_of(minutes: u64) -> PromptFacts {
        PromptFacts {
            idle: Duration::from_secs(minutes * MIN),
            ttl: cache_ttl(false),
            context_tokens: 500_000,
            billed: true,
            queued: false,
            away: false,
            nobody: false,
            enabled: true,
            asked: false,
        }
    }

    #[test]
    fn idle_just_below_the_ttl_sends_and_just_above_asks() {
        let below = PromptFacts {
            idle: Duration::from_secs(299),
            ..idle_of(0)
        };
        let above = PromptFacts {
            idle: Duration::from_secs(301),
            ..idle_of(0)
        };
        assert_eq!(step(&below), Step::Send);
        assert_eq!(step(&above), Step::Ask);
    }

    #[test]
    fn a_small_context_is_never_asked_about() {
        let small = PromptFacts {
            context_tokens: 39_999,
            ..idle_of(30)
        };
        let at_minimum = PromptFacts {
            context_tokens: 40_000,
            ..idle_of(30)
        };
        assert_eq!(step(&small), Step::Send);
        assert_eq!(step(&at_minimum), Step::Ask);
    }

    #[test]
    fn a_free_local_model_is_never_asked_about() {
        let local = PromptFacts {
            billed: false,
            ..idle_of(30)
        };
        assert_eq!(step(&local), Step::Send);
    }

    #[test]
    fn one_hour_retention_keeps_the_cache_for_an_hour() {
        let long = |minutes| PromptFacts {
            ttl: cache_ttl(true),
            ..idle_of(minutes)
        };
        assert_eq!(step(&long(30)), Step::Send, "a 30 min idle is inside 1 h");
        assert_eq!(step(&long(61)), Step::Ask);
        assert_eq!(step(&idle_of(30)), Step::Ask, "the same idle is past the 5 min default");
    }

    #[test]
    fn away_mode_logs_instead_of_asking() {
        let away = PromptFacts {
            away: true,
            ..idle_of(30)
        };
        assert_eq!(step(&away), Step::Log);
    }

    #[test]
    fn with_nobody_there_a_large_context_is_compacted_and_never_sent_as_it_is() {
        let nobody = PromptFacts {
            nobody: true,
            ..idle_of(30)
        };
        assert_eq!(step(&nobody), Step::Compact);
        let cancelled_before = PromptFacts { asked: true, ..nobody };
        assert_eq!(step(&cancelled_before), Step::Compact, "a cancelled question is no yes");
        let away = PromptFacts { away: true, ..nobody };
        assert_eq!(step(&away), Step::Log, "away mode decides as before");
        let small = PromptFacts {
            context_tokens: 39_999,
            ..nobody
        };
        let cached = PromptFacts {
            idle: Duration::from_mins(2),
            ..nobody
        };
        assert_eq!((step(&small), step(&cached)), (Step::Send, Step::Send));
    }

    #[test]
    fn a_long_message_is_cut_in_the_question() {
        assert_eq!(first_words("one\ntwo"), "one");
        let cut = first_words(&"\u{e4}b ".repeat(40));
        assert!(cut.ends_with('\u{2026}') && cut.chars().count() <= 101, "{cut}");
    }

    /// Answers the idle question with "send as is".
    async fn send_as_is(ui: &mut tokio::sync::mpsc::UnboundedReceiver<UiRequest>) {
        let Some(UiRequest::Select { reply, .. }) = ui.recv().await else {
            panic!("the first prompt asks")
        };
        reply.send(Some(0)).unwrap();
    }

    #[tokio::test]
    async fn one_question_per_idle_period_and_none_while_queued_or_disabled() {
        let asked = PromptFacts {
            asked: true,
            ..idle_of(30)
        };
        let queued = PromptFacts {
            queued: true,
            ..idle_of(30)
        };
        let disabled = PromptFacts {
            enabled: false,
            ..idle_of(30)
        };
        assert_eq!(step(&asked), Step::Send);
        assert_eq!(step(&queued), Step::Send);
        assert_eq!(step(&disabled), Step::Send);

        // The same through the host: a second prompt after the same old response asks nothing.
        let model = Model {
            provider: "anthropic".into(),
            id: "claude-sonnet-5-5".into(),
            cost: spidair_types::ModelCost {
                input: 3.0,
                ..Default::default()
            },
            ..Model::default()
        };
        let old = spidair_types::AssistantMessage {
            timestamp: 10,
            usage: spidair_types::Usage {
                total_tokens: 500_000,
                ..Default::default()
            },
            ..Default::default()
        };
        let agent = agent_with(model, vec![Message::Assistant(old)]);
        let (controls, mut ui) = crate::interactive::tests::controls(agent, Vec::new());
        let answer = send_as_is(&mut ui);
        let (first, ()) = tokio::join!(before_prompt(&controls, None), answer);
        assert!(first, "sent as is");
        let second = tokio::time::timeout(Duration::from_secs(5), before_prompt(&controls, None))
            .await
            .expect("the second prompt waits for no question");
        assert!(second);
        let sent = crate::interactive::tests::drain(&mut ui);
        assert!(!sent.iter().any(|r| matches!(r, UiRequest::Select { .. })), "{sent:?}");
    }

    #[test]
    fn a_reply_stopped_after_its_first_words_read_the_cache_and_one_that_never_began_did_not() {
        use spidair_types::{AssistantMessage, ContentBlock, StopReason, Usage};
        let reply = |timestamp, tokens, content: Vec<ContentBlock>, stop_reason| {
            Message::Assistant(AssistantMessage {
                timestamp,
                content,
                stop_reason,
                usage: Usage {
                    input: tokens,
                    total_tokens: tokens,
                    ..Usage::default()
                },
                ..AssistantMessage::default()
            })
        };
        let words = || vec![ContentBlock::text("so far")];
        let answered = reply(10, 50_000, words(), StopReason::Stop);
        let stopped = reply(20, 0, words(), StopReason::Aborted);
        let never_began = reply(30, 0, Vec::new(), StopReason::Aborted);
        assert_eq!(
            last_response(&[answered.clone(), stopped, never_began.clone()]),
            Some((20, 50_000))
        );
        assert_eq!(last_response(&[answered, never_began]), Some((10, 50_000)));
    }

    #[test]
    fn the_last_response_gives_its_timestamp_and_usage() {
        use spidair_types::{AssistantMessage, Usage};
        let assistant = AssistantMessage {
            timestamp: 42,
            usage: Usage {
                total_tokens: 50_000,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        assert_eq!(last_response(&[Message::Assistant(assistant)]), Some((42, 50_000)));
        assert_eq!(last_response(&[]), None);
    }

    /// A session compacted at `compacted_ms` whose kept assistant answered with `kept_tokens` before the compaction:
    /// the messages `build_context` gives after a compaction, as a resume or the agent after `compact` holds them.
    fn compacted(compacted_ms: u64, kept_tokens: u64) -> Vec<Message> {
        use spidair_types::{AssistantMessage, CompactionSummaryMessage, Usage};
        vec![
            Message::CompactionSummary(CompactionSummaryMessage {
                summary: "the summary".into(),
                tokens_before: kept_tokens,
                timestamp: compacted_ms,
                ..CompactionSummaryMessage::default()
            }),
            Message::Assistant(AssistantMessage {
                timestamp: compacted_ms - 1_000,
                usage: Usage {
                    total_tokens: kept_tokens,
                    ..Usage::default()
                },
                ..AssistantMessage::default()
            }),
        ]
    }

    /// An agent on `model` holding `messages`; its provider is never asked.
    fn agent_with(model: Model, messages: Vec<Message>) -> spidair_agent::Agent {
        let (started, _) = tokio::sync::mpsc::unbounded_channel();
        let provider = std::sync::Arc::new(crate::interactive::tests::Gated {
            gate: std::sync::Arc::new(tokio::sync::Semaphore::new(0)),
            started,
        });
        let agent = spidair_agent::Agent::new(spidair_agent::AgentConfig::new(provider, model));
        agent.replace_messages(messages);
        agent
    }

    #[tokio::test]
    async fn after_a_compaction_the_kept_usage_is_no_response_and_no_switch_warning_follows() {
        // The issue's session: 431279 tokens of usage, a model switch and a compaction, then the prompt "hi".
        let messages = compacted(10_000_000, 431_279);
        assert_eq!(last_response(&messages), None, "no size from before the compaction");
        let from = Model {
            provider: "anthropic".into(),
            id: "claude-sonnet-5-5".into(),
            ..Model::default()
        };
        let to = Model {
            provider: "anthropic".into(),
            id: "claude-opus-5-5".into(),
            cost: spidair_types::ModelCost {
                input: 5.0,
                ..Default::default()
            },
            ..Model::default()
        };
        let agent = agent_with(from, messages);
        let (controls, mut ui) = crate::interactive::tests::controls(agent, vec![to]);
        let switch = spidair_tui::app::AppCommand::SetModel {
            provider: "anthropic".into(),
            model_id: "claude-opus-5-5".into(),
        };
        assert!(crate::interactive::apply(&controls, switch).await);
        let sent = crate::interactive::tests::drain(&mut ui);
        assert!(
            sent.iter()
                .any(|r| matches!(r, UiRequest::Notify { text, .. } if text == "Model: anthropic/claude-opus-5-5")),
            "the switch happened: {sent:?}"
        );
        assert!(
            !sent.iter().any(|r| matches!(r, UiRequest::CacheBust { .. })),
            "no warning follows a compaction: {sent:?}"
        );
    }

    #[test]
    fn a_response_after_the_compaction_is_the_size_again() {
        use spidair_types::{AssistantMessage, Usage};
        let mut messages = compacted(10_000_000, 431_279);
        messages.push(Message::Assistant(AssistantMessage {
            timestamp: 10_000_500,
            usage: Usage {
                total_tokens: 56_137,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        }));
        assert_eq!(last_response(&messages), Some((10_000_500, 56_137)));
    }
}
