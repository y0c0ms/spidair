//! The busts the engine can predict, asked before they are sent (operator decision, 2026-12-17, issue y0c0ms/spidair-private#53,
//! DECISIONS.md "Busts the engine can predict"). Interactive only; print and RPC mode have no question channel.
//!
//! - A thinking-level change that re-reads the cached prompt (`spidair_provider::rereads_the_cache`: any change on a model
//!   without a cache-safe switch, and thinking off or on wherever it is not measured to keep the cache); the question is asked at
//!   the `/thinking` (see `Controls::set_thinking`).
//! - The first request of a resumed session whose fixed request settings differ from its last request's (an engine
//!   update): [`settings_change`] decides; the question is asked before the prompt is sent ([`before_resumed_prompt`]), and
//!   before a run the engine starts by itself after a restart ([`before_own_run`]): the message it goes on with, the messages
//!   that were queued, a result that was still owed.
//!
//! The cost is what the re-read costs: the cached prefix of the last request at the cache-write price (`rewrite_cost`).
//! A model switch does not come here: a new model always starts a new cache, and its warning is on the screen only.

use std::sync::OnceLock;

use spidair_provider::{format_usd, rewrite_cost};
use spidair_types::{AssistantMessage, Message, Model, StopReason, ThinkingLevel, ToolDef};

use spidair_agent::Agent;

use super::Controls;
use super::cache_idle::away_on;
use super::money_question::{Answer, ask, compact_alone, say};
use crate::ext_host::log_line;

/// The answers of the thinking-level question, in the order the dialog shows them.
const LEVEL_CHOICES: [&str; 3] = [
    "Switch now",
    "Compact, then switch\tkeeps a summary only",
    "Keep the current level\tnothing changes",
];

/// The answers of the resumed-session question, in the order the dialog shows them.
pub(super) const RESUME_CHOICES: [&str; 3] = [
    "Send now",
    "Compact first, then send\tsends a summary instead",
    "Not now\tyour text stays in the prompt",
];

/// The answers when a program's message raised it.
pub(super) const PROGRAM_CHOICES: [&str; 3] = [
    "Send now",
    "Compact first, then send\tsends a summary instead",
    "Not now\tit goes with your next message",
];

/// The answers of the question before a run the engine starts by itself.
const OWN_RUN_CHOICES: [&str; 3] = [
    "Go on now",
    "Compact first, then go on\tkeeps a summary only",
    "Not now\tit goes on with your next message",
];

/// When this process started: an answer from before that was made by another one, maybe of another build.
pub(super) fn process_start() -> u64 {
    static START: OnceLock<u64> = OnceLock::new();
    *START.get_or_init(spidair_types::ids::now_ms)
}

/// The last assistant message of a request the provider answered. A reply that failed with no input counted (a usage limit, a
/// lost connection) says nothing about the cache: the one before it does.
pub(crate) fn last_answered(messages: &[Message]) -> Option<&AssistantMessage> {
    messages.iter().rev().find_map(|m| match m {
        Message::Assistant(a) => {
            let failed = matches!(a.stop_reason, StopReason::Error | StopReason::Aborted);
            (!failed || a.usage.context_tokens() > 0).then_some(a)
        }
        _ => None,
    })
}

/// The request the next request is compared with: the session's last answered one (see [`last_answered`]), unless a
/// compaction came after it (the kept usage is then from before the rewrite, see `cache_idle::last_response`).
pub(crate) fn last_request(messages: &[Message]) -> Option<&AssistantMessage> {
    let compacted_at = messages.iter().rev().find_map(|m| match m {
        Message::CompactionSummary(s) => Some(s.timestamp),
        _ => None,
    });
    let last = last_answered(messages)?;
    compacted_at.is_none_or(|t| last.timestamp > t).then_some(last)
}

/// The cached prefix of a request in tokens: what it read from the cache and what it wrote to it.
fn cached_prefix(last: &AssistantMessage) -> u64 {
    last.usage.cache_read + last.usage.cache_write
}

/// The tokens a resumed session's first request re-writes, when that request differs in its fixed request settings from
/// the session's last request (`spidair_provider::request_settings`, which includes the system prompt): the model is the
/// same, it takes the mid-conversation effort, and the last request was sent with other settings or none (a session
/// written before they were recorded). `None` when no change is predicted, or when the last request's cached prefix is
/// unknown (nothing to price).
///
/// `tools` are the ones the next request declares. They count for an answer from before `started` (see [`process_start`]):
/// in one process the list changes by what the operator or the model does, not by an update.
pub(crate) fn settings_change(
    model: &Model,
    system_prompt: &str,
    tools: &[ToolDef],
    messages: &[Message],
    started: u64,
) -> Option<u64> {
    let current = spidair_provider::request_settings(model, system_prompt, tools)?;
    let last = last_request(messages)?;
    let same_model = last.provider == model.provider && last.model == model.id;
    let with_tools = last.timestamp < started;
    let same = |recorded: &str| spidair_provider::same_request_settings(recorded, &current, with_tools);
    if !same_model || last.request_settings.as_deref().is_some_and(same) {
        return None;
    }
    let tokens = cached_prefix(last);
    (tokens > 0).then_some(tokens)
}

/// The text of the cost of re-writing `tokens` of the cached prompt: the tokens, and the dollars at the cache-write price
/// when the model prices it (`rewrite_cost`).
fn rewrite_clause(model: &Model, tokens: u64, long_retention: bool) -> String {
    let dollars =
        rewrite_cost(model, tokens, long_retention).map_or(String::new(), |usd| format!(", about {}", format_usd(usd)));
    format!("about {} tokens{dollars}", grouped(tokens))
}

/// The question of a thinking-level change that re-reads the cached prompt: what it costs on the first line, why under it.
/// `effort` is what the session's requests are sent at, `tokens` the cached prefix of the last request (0 when unknown: the
/// question then names no amount).
pub(crate) fn level_question(
    model: &Model,
    effort: ThinkingLevel,
    level: ThinkingLevel,
    tokens: u64,
    long_retention: bool,
) -> String {
    let (cost, amount) = if tokens == 0 {
        (None, String::new())
    } else {
        let cost = rewrite_cost(model, tokens, long_retention);
        (cost, format!(", about {} tokens", grouped(tokens)))
    };
    // Between other levels many of these models switch freely: the question says what it is about.
    let (change, what) = if !spidair_provider::crosses_off(effort, level) {
        (
            format!("Changing the thinking level to {}", level.as_str()),
            "changing the thinking effort",
        )
    } else if level == ThinkingLevel::Off {
        ("Turning thinking off".to_owned(), "turning thinking off")
    } else {
        (
            format!("Turning thinking on ({})", level.as_str()),
            "turning thinking on",
        )
    };
    let title = cost.map_or_else(
        || format!("{change} reads the whole conversation again"),
        |usd| format!("{change} costs about {}", format_usd(usd)),
    );
    format!(
        "{title}\n{} does not support {what} mid-session without re-reading the cached prompt{amount}.",
        model.provider
    )
}

/// The question before a resumed session's first request, which re-writes `tokens` of the cached prompt: what it costs on
/// the first line, why under it.
pub(crate) fn resume_question(model: &Model, tokens: u64, long_retention: bool) -> String {
    format!(
        "{}\nspidair or its settings changed since this conversation's last message, so {} cannot use what it has cached. \
         It reads the conversation again, about {} tokens. This happens once.",
        send_title(rewrite_cost(model, tokens, long_retention)),
        model.provider,
        grouped(tokens),
    )
}

/// The first line of a question before a message whose conversation is read again.
pub(super) fn send_title(cost: Option<f64>) -> String {
    cost.map_or_else(
        || "The next message sends the whole conversation again".to_owned(),
        |usd| format!("The next message costs about {}", format_usd(usd)),
    )
}

/// `n` with a comma between each three digits: `188,400`.
pub(super) fn grouped(n: u64) -> String {
    spidair_tui::panel::files::walk::thousands(usize::try_from(n).unwrap_or(usize::MAX))
}

/// The thinking-level question for `level`, when the cached prompt is re-read by it: asks, and returns the answer index
/// (`None` when cancelled, or when nobody answered: the level is kept). The cost is the last request's cached prefix.
pub(super) async fn ask_level(controls: &Controls, effort: ThinkingLevel, level: ThinkingLevel) -> Option<usize> {
    let model = controls.agent.config().model;
    let tokens = last_request(&controls.agent.messages()).map_or(0, cached_prefix);
    let question = level_question(&model, effort, level, tokens, controls.long_retention());
    match ask(controls, &question, &LEVEL_CHOICES, "the level stays as it is").await {
        Answer::Choice(chosen) => Some(chosen),
        Answer::Cancelled => None,
        Answer::Nobody => {
            say(controls, &question, "the level stays as it is");
            None
        }
    }
}

/// The model and the tokens that the next request re-writes, when its settings changed since the session's last one.
fn predicted(controls: &Controls) -> Option<(Model, u64)> {
    predicted_of(&controls.agent)
}

/// [`predicted`] for what has only the agent.
pub(super) fn predicted_of(agent: &Agent) -> Option<(Model, u64)> {
    let config = agent.config();
    let tools = agent.next_request_tools();
    let messages = agent.messages();
    let tokens = settings_change(&config.model, &config.system_prompt, &tools, &messages, process_start())?;
    Some((config.model, tokens))
}

/// Asks before a run the engine starts by itself after a restart (nobody typed a prompt for it) when it re-writes the cached
/// prompt. `false`: not now, or the compaction failed; the caller keeps what the run was for until the operator's next
/// message (see `money_question::keep_unsent`).
pub(super) async fn before_own_run(controls: &Controls) -> bool {
    before_rewrite(controls, &OWN_RUN_CHOICES).await
}

/// Asks before a resumed session's first request when its settings changed (see [`settings_change`]): the operator's prompt,
/// or a program's message (`program`). `false` when it is not to be sent now.
pub(super) async fn before_resumed_prompt(controls: &Controls, program: bool) -> bool {
    let choices = if program { &PROGRAM_CHOICES } else { &RESUME_CHOICES };
    before_rewrite(controls, choices).await
}

/// The question of both. Only when the agent is idle: a queued prompt is sent by a run that has already made its request. In
/// away mode nobody can answer: the request goes out, and the log says what it cost. With nobody at the terminal the
/// conversation is compacted first.
async fn before_rewrite(controls: &Controls, choices: &[&str]) -> bool {
    if !controls.agent.is_idle() {
        return true;
    }
    let Some((model, tokens)) = predicted(controls) else {
        return true;
    };
    let long_retention = controls.long_retention();
    if away_on(controls) {
        log_line(&format!(
            "this build's first request of the session re-writes {}: sent without a question, away mode",
            rewrite_clause(&model, tokens, long_retention)
        ));
        return true;
    }
    let question = resume_question(&model, tokens, long_retention);
    match ask(controls, &question, choices, "it compacts first by itself").await {
        Answer::Choice(0) => true,
        Answer::Choice(1) => controls.compact().await,
        // Not now, Esc, or a compaction that failed.
        Answer::Choice(_) | Answer::Cancelled => false,
        Answer::Nobody => compact_alone(controls, &question, tokens).await,
    }
}

#[cfg(test)]
mod tests {
    use spidair_types::{AssistantMessage, CompactionSummaryMessage, ModelCost, Usage, UserMessage};

    use super::*;

    fn model(id: &str, mid_convo: bool) -> Model {
        Model {
            provider: "anthropic".into(),
            id: id.into(),
            api: "anthropic-messages".into(),
            reasoning: true,
            cost: ModelCost {
                input: 3.0,
                cache_write: 3.75,
                ..ModelCost::default()
            },
            compat: mid_convo.then(|| serde_json::json!({"supportsMidConvoEffort": true})),
            ..Model::default()
        }
    }

    /// The log line of a question nobody was asked: the tokens, and the dollars where the model has a price.
    #[test]
    fn the_logged_cost_has_the_tokens_and_the_dollars_of_a_priced_model() {
        let priced = model("claude", false);
        let usd = rewrite_cost(&priced, 188_400, false)
            .map(format_usd)
            .unwrap_or_default();
        assert_eq!(
            rewrite_clause(&priced, 188_400, false),
            format!("about 188,400 tokens, about {usd}")
        );
        let free = Model {
            cost: ModelCost::default(),
            ..priced
        };
        assert_eq!(rewrite_clause(&free, 188_400, false), "about 188,400 tokens");
    }

    /// An answer of `model` at `timestamp` whose request read `read` and wrote `write` cached tokens, sent with `settings`.
    fn answer(model: &Model, timestamp: u64, read: u64, write: u64, settings: Option<&str>) -> Message {
        Message::Assistant(AssistantMessage {
            provider: model.provider.clone(),
            model: model.id.clone(),
            timestamp,
            usage: Usage {
                cache_read: read,
                cache_write: write,
                ..Usage::default()
            },
            request_settings: settings.map(str::to_owned),
            ..AssistantMessage::default()
        })
    }

    fn prompt() -> Message {
        Message::User(UserMessage::new("hi"))
    }

    #[test]
    fn the_level_question_names_the_model_the_level_and_the_reread_cost() {
        use ThinkingLevel::{High, Medium, Off};
        let plain = model("claude-sonnet-4-5", false);
        for (effort, level, change, what) in [
            (
                Medium,
                High,
                "Changing the thinking level to high",
                "changing the thinking effort",
            ),
            (Medium, Off, "Turning thinking off", "turning thinking off"),
            (Off, High, "Turning thinking on (high)", "turning thinking on"),
        ] {
            assert_eq!(
                level_question(&plain, effort, level, 50_000, false),
                format!(
                    "{change} costs about $0.19\nanthropic does not support {what} mid-session without re-reading the \
                     cached prompt, about 50,000 tokens."
                )
            );
        }
        assert!(level_question(&plain, Medium, High, 0, false).ends_with("re-reading the cached prompt."));
    }

    #[test]
    fn a_resume_is_predicted_only_for_the_same_mid_convo_model_with_other_or_no_settings() {
        let native = model("claude-haiku-5-5", true);
        let old = [prompt(), answer(&native, 10, 40_000, 10_000, None)];
        assert_eq!(
            settings_change(&native, "system", &[], &old, 100),
            Some(50_000),
            "an old session: no settings recorded"
        );
        let stamp = spidair_provider::request_settings(&native, "system", &[]).expect("a mid-convo model");
        let current = [prompt(), answer(&native, 10, 40_000, 10_000, Some(&stamp))];
        assert_eq!(
            settings_change(&native, "system", &[], &current, 100),
            None,
            "written by this build"
        );
        assert_eq!(
            settings_change(&native, "another system prompt", &[], &current, 100),
            Some(50_000),
            "a system prompt of another text is part of the settings"
        );
        let other = [prompt(), answer(&native, 10, 40_000, 10_000, Some("older"))];
        assert_eq!(settings_change(&native, "system", &[], &other, 100), Some(50_000));
        let empty_usage = [prompt(), answer(&native, 10, 0, 0, None)];
        assert_eq!(
            settings_change(&native, "system", &[], &empty_usage, 100),
            None,
            "the prefix is unknown: no question"
        );
        let other_model = [
            prompt(),
            answer(&model("claude-opus-5-5", true), 10, 40_000, 10_000, None),
        ];
        assert_eq!(
            settings_change(&native, "system", &[], &other_model, 100),
            None,
            "a switch does not ask"
        );
        assert_eq!(
            settings_change(&model("claude-sonnet-4-5", false), "system", &[], &old, 100),
            None,
            "no mid-convo settings"
        );
    }

    #[test]
    fn a_reply_that_failed_before_the_model_read_anything_does_not_hide_the_request_before_it() {
        let native = model("claude-haiku-5-5", true);
        let mut limit = answer(&native, 20, 0, 0, None);
        if let Message::Assistant(a) = &mut limit {
            a.stop_reason = StopReason::Error;
            a.error_message = Some("429 usage limit reached".into());
        }
        let ended_on_a_limit = [prompt(), answer(&native, 10, 40_000, 10_000, None), prompt(), limit];
        assert_eq!(
            settings_change(&native, "system", &[], &ended_on_a_limit, 100),
            Some(50_000),
            "the cached prompt is the last answered request's"
        );
        assert_eq!(last_request(&ended_on_a_limit).map(|a| a.timestamp), Some(10));
    }

    /// A reply the operator stopped, with its input counted, was answered by the provider: it wrote the cache, so it is the
    /// request the next one is compared with.
    #[test]
    fn a_stopped_reply_with_its_input_counted_is_the_last_request() {
        let native = model("claude-haiku-5-5", true);
        let mut stopped = answer(&native, 20, 45_000, 5_000, None);
        if let Message::Assistant(a) = &mut stopped {
            a.stop_reason = StopReason::Aborted;
        }
        let messages = [prompt(), answer(&native, 10, 40_000, 10_000, None), prompt(), stopped];
        assert_eq!(last_request(&messages).map(|a| a.timestamp), Some(20));
    }

    /// An answer stamped in the same millisecond as the summary is one the summary stands for, not one after it.
    #[test]
    fn an_answer_of_the_compactions_own_millisecond_is_from_before_it() {
        let native = model("claude-haiku-5-5", true);
        let messages = [
            answer(&native, 20, 40_000, 10_000, None),
            Message::CompactionSummary(CompactionSummaryMessage {
                summary: "the summary".into(),
                timestamp: 20,
                ..CompactionSummaryMessage::default()
            }),
        ];
        assert_eq!(last_request(&messages).map(|a| a.timestamp), None);
    }

    /// Tools are compared for an answer from before this process started: an answer of an earlier day is one.
    #[test]
    fn an_answer_of_an_earlier_day_is_from_before_this_process() {
        assert!(process_start() > 1_700_000_000_000);
        assert_eq!(process_start(), process_start(), "one moment for the whole process");
    }

    #[test]
    fn a_compaction_after_the_last_request_leaves_nothing_to_predict() {
        let native = model("claude-haiku-5-5", true);
        let compacted = [
            answer(&native, 10, 40_000, 10_000, None),
            Message::CompactionSummary(CompactionSummaryMessage {
                summary: "the summary".into(),
                timestamp: 20,
                ..CompactionSummaryMessage::default()
            }),
        ];
        assert_eq!(last_request(&compacted).map(|a| a.timestamp), None);
        assert_eq!(settings_change(&native, "system", &[], &compacted, 100), None);
        let after = [compacted[1].clone(), answer(&native, 30, 0, 5_000, None)];
        assert_eq!(
            settings_change(&native, "system", &[], &after, 100),
            Some(5_000),
            "a request after the compaction counts"
        );
    }

    #[test]
    fn the_resume_question_names_the_settings_and_the_rewrite() {
        let native = model("claude-haiku-5-5", true);
        let text = resume_question(&native, 50_000, false);
        assert!(
            text.contains("spidair or its settings changed since this conversation's last message"),
            "{text}"
        );
        assert!(
            text.starts_with("The next message costs about $0.19\n") && text.contains("about 50,000 tokens"),
            "{text}"
        );
    }

    #[test]
    fn a_model_without_a_write_price_names_the_tokens_only() {
        let free = Model {
            cost: ModelCost::default(),
            ..model("claude-sonnet-4-5", false)
        };
        let text = level_question(&free, ThinkingLevel::High, ThinkingLevel::Low, 1_000, false);
        assert!(text.contains("cached prompt, about 1,000 tokens."), "{text}");
    }

    /// The tool list comes first in the cached prompt. On 12-21 18:29 a restart into a build with another description read
    /// nothing from the cache, and its record said "same".
    #[test]
    fn a_changed_tool_description_is_a_change_after_a_restart_only() {
        let native = model("claude-haiku-5-5", true);
        let tool = |description: &str| ToolDef {
            name: "bash".into(),
            description: description.into(),
            ..ToolDef::default()
        };
        let (before, after) = ([tool("Runs a command.")], [tool("Runs a shell command.")]);
        let stamp = spidair_provider::request_settings(&native, "system", &before).expect("a mid-convo model");
        let messages = [prompt(), answer(&native, 10, 40_000, 10_000, Some(&stamp))];
        assert_eq!(settings_change(&native, "system", &after, &messages, 100), Some(50_000));
        assert_eq!(settings_change(&native, "system", &before, &messages, 100), None);
        assert_eq!(
            settings_change(&native, "system", &after, &messages, 5),
            None,
            "an answer of this process"
        );
        // A record from before the tools were in it is not a change: no session asks once for nothing.
        let old = stamp.rsplit_once('/').expect("three parts").0;
        let messages = [prompt(), answer(&native, 10, 40_000, 10_000, Some(old))];
        assert_eq!(settings_change(&native, "system", &after, &messages, 100), None);
        assert_eq!(settings_change(&native, "other", &after, &messages, 100), Some(50_000));
    }
}
