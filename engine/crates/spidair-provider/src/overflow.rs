//! Context overflow detection (Pi's `utils/overflow.js`, the patterns as plain substrings).

use spidair_types::{AssistantMessage, StopReason};

/// What an error text names, as the engine must act on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// The conversation is too long for the model's context window: compact at once, never wait for a reset.
    ContextOverflow,
    /// A rate or usage limit: wait for the reset, never compact.
    Limit,
    /// Neither: retry, or show the error as the API said.
    Other,
}

/// Texts that can only mean a full context window: these count as an overflow whatever the status says (`429 prompt is
/// too long: ...` is a conversation too long that arrived with a limit's status).
const OVERFLOW_CLEAR: [&str; 17] = [
    "prompt is too long",
    "prompt too long",
    "prompt exceeds max length",
    "request_too_large",
    "input is too long for requested model",
    "exceeds the context window",
    "maximum context length",
    "context window exceeded",
    "maximum prompt length is",
    "reduce the length of the messages",
    "maximum allowed input length",
    "longer than the model's context length",
    "exceeds the available context size",
    "greater than the context length",
    "context window exceeds limit",
    "model_context_window_exceeded",
    "context_length_exceeded",
];

/// Texts that mean a full context without a limit's status, but with one may be a rate or quota limit: `429 too many
/// tokens, please wait`, `429 exceeds the limit of 40000 tokens per day`.
const OVERFLOW_AMBIGUOUS: [&str; 7] = [
    "too many tokens",
    "input token count",
    "exceeded model token limit",
    "token limit exceeded",
    "configured context size",
    "range of input length should be",
    "context length exceeded",
];

/// Texts of a rate or usage limit (lowercase). `429` is matched as a whole word.
const LIMIT_PHRASES: [&str; 14] = [
    "rate limit",
    "rate_limit",
    "rate-limit",
    "ratelimit",
    "usage limit",
    "too many requests",
    "exceed your account",
    "hit your limit",
    "quota",
    "throttling error",
    "throttlingexception",
    "resource_exhausted",
    "per minute",
    "per day",
];

/// Whether `text` (lowercase) names a rate or usage limit: the word `429`, or a limit's phrase.
fn names_a_limit(text: &str) -> bool {
    let has_429 = text
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|word| word == "429");
    has_429 || LIMIT_PHRASES.iter().any(|p| text.contains(p))
}

/// Classifies an error text: a full context window, a rate or usage limit, or neither. One place decides, so that the
/// agent's compaction and its wait for a limit cannot disagree about the same text.
pub fn classify_error_text(text: &str) -> FailureKind {
    let lower = text.to_lowercase();
    let status = |code: &str| lower.starts_with(&format!("{code} ")) || lower.starts_with(&format!("{code}:"));
    let status_413 = status("413") || lower == "413";
    // "exceeds the limit of" counts only with a number after it: the phrase alone is used of images and files too.
    let exceeds_limit = lower
        .match_indices("exceeds the limit of ")
        .any(|(at, phrase)| lower[at + phrase.len()..].starts_with(|c: char| c.is_ascii_digit()));
    if status_413 || OVERFLOW_CLEAR.iter().any(|p| lower.contains(p)) {
        return FailureKind::ContextOverflow;
    }
    if names_a_limit(&lower) {
        return FailureKind::Limit;
    }
    // "service unavailable" is the provider being busy, not a context too long (Bedrock's "service unavailable: too many
    // tokens"): retried, neither compacted for nor waited for.
    if !lower.contains("service unavailable:")
        && (exceeds_limit || OVERFLOW_AMBIGUOUS.iter().any(|p| lower.contains(p)))
    {
        return FailureKind::ContextOverflow;
    }
    FailureKind::Other
}

/// Real error texts of the providers (Anthropic, `OpenAI`, Google, `OpenRouter`, `opencode` and the local gateways) and
/// what each names: the one table the provider's and the agent's tests both read, so the two cannot disagree again.
pub const FAILURE_TEXTS: &[(&str, FailureKind)] = &[
    // A full context window.
    (
        "400 prompt is too long: 213462 tokens > 200000 maximum",
        FailureKind::ContextOverflow,
    ),
    // A conversation too long that arrived with a limit's status: still compacted, never waited for.
    (
        "429 prompt is too long: 213462 tokens > 200000 maximum",
        FailureKind::ContextOverflow,
    ),
    (
        "Your input exceeds the context window of this model",
        FailureKind::ContextOverflow,
    ),
    ("context_length_exceeded", FailureKind::ContextOverflow),
    (
        "400 the input exceeds the limit of 200000 tokens",
        FailureKind::ContextOverflow,
    ),
    ("413 {\"error\":{}}", FailureKind::ContextOverflow),
    ("input is too long for requested model", FailureKind::ContextOverflow),
    ("400 token limit exceeded", FailureKind::ContextOverflow),
    // A rate or usage limit.
    (
        "429 {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"...\"}}",
        FailureKind::Limit,
    ),
    ("You've hit your limit · resets 3pm", FailureKind::Limit),
    (
        "This request would exceed your account's rate limit. Please try again later.",
        FailureKind::Limit,
    ),
    ("Usage limit reached for this subscription", FailureKind::Limit),
    ("insufficient quota: monthly quota exceeded", FailureKind::Limit),
    (
        "429 {\"message\":\"Tokens per minute limit exceeded - too many tokens processed.\"}",
        FailureKind::Limit,
    ),
    (
        "ThrottlingException: Too many tokens, please wait before trying again.",
        FailureKind::Limit,
    ),
    ("429 Too Many Requests", FailureKind::Limit),
    ("429 Too many tokens, please wait", FailureKind::Limit),
    ("429 exceeds the limit of 40000 tokens per day", FailureKind::Limit),
    ("429 too many tokens", FailureKind::Limit),
    ("429 RESOURCE_EXHAUSTED", FailureKind::Limit),
    ("rate_limit_exceeded", FailureKind::Limit),
    ("429 token limit exceeded", FailureKind::Limit),
    // Neither: retried or shown, never compacted for and never waited for.
    ("529 overloaded_error: Overloaded", FailureKind::Other),
    // Bedrock's busy answer: it names many tokens, but is the service being unavailable.
    ("service unavailable: too many tokens", FailureKind::Other),
    ("connection reset", FailureKind::Other),
    ("400 the number of images exceeds the limit of many", FailureKind::Other),
    ("4131 bytes", FailureKind::Other),
];

/// True when `message` failed (or silently truncated) because the input did not fit the context window
/// (Pi's `isContextOverflow`); `context_window` 0 skips the usage based checks.
pub fn is_context_overflow(message: &AssistantMessage, context_window: u64) -> bool {
    if message.stop_reason == StopReason::Error
        && classify_error_text(message.error_message.as_deref().unwrap_or_default()) == FailureKind::ContextOverflow
    {
        return true;
    }
    if context_window == 0 {
        return false;
    }
    let input = message.usage.input + message.usage.cache_read;
    match message.stop_reason {
        StopReason::Stop => input > context_window,
        StopReason::Length => message.usage.output == 0 && input * 100 >= context_window * 99,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::Usage;

    fn failed(text: &str) -> AssistantMessage {
        AssistantMessage {
            stop_reason: StopReason::Error,
            error_message: Some(text.to_owned()),
            ..AssistantMessage::default()
        }
    }

    #[test]
    fn detects_overflow() {
        assert!(is_context_overflow(
            &failed("400 prompt is too long: 213462 tokens > 200000 maximum"),
            0
        ));
        assert!(is_context_overflow(&failed("413 {\"error\":{}}"), 0));
        assert!(is_context_overflow(
            &failed("the request exceeds the available context size"),
            0
        ));
        assert!(!is_context_overflow(
            &failed("ThrottlingException: Too many tokens, rate limit"),
            0
        ));
        assert!(!is_context_overflow(&failed("529 overloaded"), 0));
        let mut ok = AssistantMessage {
            stop_reason: StopReason::Stop,
            usage: Usage {
                input: 900,
                cache_read: 200,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        assert!(is_context_overflow(&ok, 1000));
        assert!(!is_context_overflow(&ok, 2000));
        ok.stop_reason = StopReason::Length;
        assert!(is_context_overflow(&ok, 1100));
        ok.usage.output = 1;
        assert!(!is_context_overflow(&ok, 1100));
        ok.stop_reason = StopReason::ToolUse;
        assert!(!is_context_overflow(&ok, 10));
    }

    #[test]
    fn a_per_minute_limit_is_not_a_context_overflow() {
        assert!(!is_context_overflow(
            &failed("429 {\"message\":\"Tokens per minute limit exceeded - too many tokens processed.\"}"),
            0
        ));
        assert!(!is_context_overflow(
            &failed("ThrottlingException: Too many tokens, please wait before trying again."),
            0
        ));
        // With a 429 a phrase that can be a limit of the rate or the quota is no overflow.
        assert!(!is_context_overflow(&failed("429 too many tokens"), 0));
        assert!(!is_context_overflow(
            &failed("429 exceeds the limit of 40000 tokens per day"),
            0
        ));
        // A phrase that can mean nothing but a full context is an overflow even with a 429 status: the conversation is
        // compacted at once, never waited for. Read by the agent's usage_limit too: one table, FAILURE_TEXTS.
        assert!(is_context_overflow(
            &failed("429 prompt is too long: 213462 tokens > 200000 maximum"),
            0
        ));
        assert!(!is_context_overflow(&failed("429 rate limit reached"), 0));
        assert!(is_context_overflow(
            &failed("400 the input exceeds the limit of 200000 tokens"),
            0
        ));
        assert!(!is_context_overflow(
            &failed("400 the number of images exceeds the limit of many"),
            0
        ));
    }

    /// Every phrase of both lists is classified as it should be, without a status and with `429 ` in front: a clear one
    /// is always a full context; an ambiguous one is only without a limit's status.
    #[test]
    fn every_phrase_of_both_overflow_lists_is_classified() {
        for phrase in OVERFLOW_CLEAR {
            assert_eq!(classify_error_text(phrase), FailureKind::ContextOverflow, "{phrase}");
            assert_eq!(
                classify_error_text(&format!("429 {phrase}")),
                FailureKind::ContextOverflow,
                "429 {phrase}"
            );
        }
        for phrase in OVERFLOW_AMBIGUOUS {
            assert_eq!(classify_error_text(phrase), FailureKind::ContextOverflow, "{phrase}");
            assert_eq!(
                classify_error_text(&format!("429 {phrase}")),
                FailureKind::Limit,
                "429 {phrase}"
            );
        }
    }

    /// Every real text of the table, read by the provider and by the agent's `usage_limit`: the two cannot disagree.
    #[test]
    fn the_failure_table_is_read_the_same_everywhere() {
        for (text, kind) in FAILURE_TEXTS {
            assert_eq!(classify_error_text(text), *kind, "{text}");
            assert_eq!(
                is_context_overflow(&failed(text), 0),
                *kind == FailureKind::ContextOverflow,
                "{text}"
            );
        }
    }

    #[test]
    fn a_413_status_is_overflow_with_a_colon_or_a_space_after_it() {
        assert!(is_context_overflow(&failed("413: payload too large"), 0));
        assert!(is_context_overflow(&failed("413 {\"error\":{}}"), 0));
        assert!(!is_context_overflow(&failed("4131 bytes"), 0));
    }

    #[test]
    fn a_stop_is_overflow_only_above_the_window() {
        let stop = |input: u64| AssistantMessage {
            stop_reason: StopReason::Stop,
            usage: Usage {
                input,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        assert!(!is_context_overflow(&stop(1000), 1000));
        assert!(is_context_overflow(&stop(1001), 1000));
    }

    #[test]
    fn a_length_cut_with_no_output_is_overflow_from_ninety_nine_percent_of_the_window() {
        let cut = |input: u64| AssistantMessage {
            stop_reason: StopReason::Length,
            usage: Usage {
                input,
                ..Usage::default()
            },
            ..AssistantMessage::default()
        };
        assert!(!is_context_overflow(&cut(989), 1000));
        assert!(is_context_overflow(&cut(990), 1000));
    }
}
