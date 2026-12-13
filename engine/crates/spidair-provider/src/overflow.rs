//! Context overflow detection (Pi's `utils/overflow.js`, the patterns as plain substrings).

use spidair_types::{AssistantMessage, StopReason};

/// Error texts of providers whose context the request overflowed (lowercase).
const OVERFLOW: [&str; 24] = [
    "prompt is too long",
    "prompt too long",
    "prompt exceeds max length",
    "request_too_large",
    "input is too long for requested model",
    "exceeds the context window",
    "maximum context length",
    "context window exceeded",
    "input token count",
    "maximum prompt length is",
    "reduce the length of the messages",
    "maximum allowed input length",
    "longer than the model's context length",
    "exceeds the limit of",
    "exceeds the available context size",
    "greater than the context length",
    "context window exceeds limit",
    "exceeded model token limit",
    "configured context size",
    "model_context_window_exceeded",
    "range of input length should be",
    "context_length_exceeded",
    "context length exceeded",
    "token limit exceeded",
];

/// True when `message` failed (or silently truncated) because the input did not fit the context window
/// (Pi's `isContextOverflow`); `context_window` 0 skips the usage based checks.
pub fn is_context_overflow(message: &AssistantMessage, context_window: u64) -> bool {
    if message.stop_reason == StopReason::Error {
        let text = message.error_message.as_deref().unwrap_or_default().to_lowercase();
        let throttled = [
            "rate limit",
            "too many requests",
            "throttling error",
            "service unavailable:",
        ]
        .iter()
        .any(|p| text.contains(p));
        let status_413 = text.starts_with("413 ") || text.starts_with("413:") || text == "413";
        if !throttled && (status_413 || text.contains("too many tokens") || OVERFLOW.iter().any(|p| text.contains(p))) {
            return true;
        }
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
