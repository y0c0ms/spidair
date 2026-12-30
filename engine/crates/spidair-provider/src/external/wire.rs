//! Wire helpers: `~` expansion, the event lines of a stream, and answers to the UI requests.

use std::path::PathBuf;

use serde_json::{Map, Value, json};
use spidair_types::{AssistantAccumulator, AssistantEvent, Error, StopReason};

/// Expands a leading `~` (alone, or followed by `/` or `\`) to the home directory (`HOME`, else `USERPROFILE`).
pub(super) fn expand_home(text: &str) -> String {
    let home = || std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => match home() {
            Some(h) => format!("{}{rest}", h.to_string_lossy().trim_end_matches(['/', '\\'])),
            None => text.to_owned(),
        },
        _ => text.to_owned(),
    }
}

/// [`expand_home`] for a path.
pub(super) fn expand_path(path: &std::path::Path) -> PathBuf {
    PathBuf::from(expand_home(&path.to_string_lossy()))
}

/// What one line of a stream means.
pub(super) enum Step {
    /// An event to pass on (and feed to the accumulator).
    Event(AssistantEvent),
    /// The terminal `done`.
    Done(StopReason),
    /// The terminal `error`.
    Fail {
        /// Error text.
        message: String,
        /// `Aborted` or `Error`.
        reason: StopReason,
        /// May the same request succeed later?
        retryable: bool,
    },
    /// `start`.
    Skip,
    /// A line that is not an event (the text says why); the caller logs it.
    Bad(String),
}

/// Fills the counts and cost a `usage` event left out with 0, so a program may send only what it knows.
fn lenient_usage(line: &mut Value) {
    let Some(usage) = line.get_mut("usage").and_then(Value::as_object_mut) else {
        return;
    };
    for key in ["input", "output", "cacheRead", "cacheWrite", "totalTokens"] {
        usage.entry(key).or_insert(json!(0));
    }
    let cost = usage.entry("cost").or_insert_with(|| json!({}));
    if let Some(cost) = cost.as_object_mut() {
        for key in ["input", "output", "cacheRead", "cacheWrite", "total"] {
            cost.entry(key).or_insert(json!(0));
        }
    }
}

/// Reads one event line (without relying on a `message` object: the engine builds it).
pub(super) fn step(mut line: Value) -> Step {
    if let Some(obj) = line.as_object_mut() {
        obj.remove("requestId");
    }
    if line.get("type").and_then(Value::as_str) == Some("usage") {
        lenient_usage(&mut line);
    }
    let field = |k: &str| line.get(k).and_then(Value::as_str);
    match field("type") {
        Some("start") => Step::Skip,
        Some("done") => {
            let reason = field("reason").unwrap_or("stop");
            let parsed = serde_json::from_value::<StopReason>(json!(reason)).unwrap_or(StopReason::Stop);
            Step::Done(match parsed {
                StopReason::Length | StopReason::ToolUse | StopReason::Deferred => parsed,
                _ => StopReason::Stop,
            })
        }
        Some("error") => Step::Fail {
            message: field("message").unwrap_or("external provider failed").to_owned(),
            reason: if field("reason") == Some("aborted") {
                StopReason::Aborted
            } else {
                StopReason::Error
            },
            retryable: line.get("retryable").and_then(Value::as_bool).unwrap_or(false),
        },
        _ => {
            let shown = line.to_string();
            serde_json::from_value(line).map_or_else(|e| Step::Bad(format!("{e}: {shown}")), Step::Event)
        }
    }
}

/// The terminal event for `acc`: `Done` for a normal stop, `Error` for `Error` and `Aborted`.
pub(super) fn terminal(
    acc: &AssistantAccumulator,
    reason: StopReason,
    error: Option<String>,
    retryable: bool,
) -> AssistantEvent {
    let mut message = acc.message().clone();
    message.stop_reason = reason;
    message.error_message = error;
    let message = Box::new(message);
    if matches!(reason, StopReason::Error | StopReason::Aborted) {
        AssistantEvent::Error {
            reason,
            message,
            retryable,
        }
    } else {
        AssistantEvent::Done { reason, message }
    }
}

/// The text of `err` without its `provider:` prefix.
pub(super) fn error_text(err: &Error) -> String {
    match err {
        Error::Provider { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// `extension_ui_response` for request `id`.
pub(super) fn ui_response(id: &str, answer: Option<String>) -> Value {
    match answer {
        Some(value) => json!({"type": "extension_ui_response", "id": id, "value": value}),
        None => json!({"type": "extension_ui_response", "id": id, "cancelled": true}),
    }
}

/// The string field `key` of `obj`.
pub(super) fn str_of(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key).and_then(Value::as_str).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_without_counts_or_cost_defaults_to_zero() {
        let Step::Event(AssistantEvent::Usage { usage }) =
            step(json!({"type": "usage", "usage": {"input": 7}, "requestId": "s1"}))
        else {
            panic!("not a usage event");
        };
        assert_eq!((usage.input, usage.output, usage.total_tokens), (7, 0, 0));
        assert!(usage.cost.total.abs() < f64::EPSILON);
    }

    #[test]
    fn a_line_that_does_not_parse_is_reported_not_dropped() {
        let Step::Bad(text) = step(json!({"type": "text_delta", "contentIndex": "x"})) else {
            panic!("expected Bad");
        };
        assert!(text.contains("text_delta"), "{text}");
        assert!(matches!(step(json!({"type": "start"})), Step::Skip));
    }

    #[test]
    fn a_tilde_alone_or_before_a_separator_is_the_home_directory_and_other_text_is_kept() {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .expect("the test environment has a home directory");
        let home = home.trim_end_matches(['/', '\\']);
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("~/notes"), format!("{home}/notes"));
        assert_eq!(expand_home("~\\notes"), format!("{home}\\notes"));
        assert_eq!(
            expand_home("~user/notes"),
            "~user/notes",
            "another user's home is not expanded"
        );
        assert_eq!(
            expand_home("a/~/notes"),
            "a/~/notes",
            "a tilde inside a path is not expanded"
        );
        assert_eq!(expand_home(""), "");
    }
}
