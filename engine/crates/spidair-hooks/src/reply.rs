//! What one hook command asked for, and how its exit status and output are read.

use std::time::Duration;

use serde_json::{Map, Value};

use crate::process::{Captured, Finished};

/// The effects of one hook command. Empty when it allowed everything.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Reply {
    /// Refuses the action (tool call, prompt); the reason goes to the model or the user.
    pub(crate) block: Option<String>,
    /// Extra text: appended to the tool output, or reported for a prompt.
    pub(crate) context: Option<String>,
    /// `continue: false`: the run ends.
    pub(crate) stop: Option<String>,
}

impl Reply {
    /// Whether the hook said no: a block or a stop.
    pub(crate) fn refuses(&self) -> bool {
        self.block.is_some() || self.stop.is_some()
    }
}

/// Why a command gave no usable reply. Both are reported.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Problem {
    /// The hook ended with an error of its own, or printed text that is no answer: it did not refuse, and the turn goes on.
    Failed(String),
    /// The hook may have refused and nobody can tell: an event it can refuse is refused.
    Unreadable(String),
}

/// Reads an ended command. A refusal that was read holds however the command ended.
pub(crate) fn read(done: &Finished, timeout: Duration) -> Result<Reply, Problem> {
    let stderr = spidair_proctree::output::decode(&done.stderr.bytes);
    let code = done.status.and_then(|s| s.code());
    if code == Some(2) && !done.timed_out {
        return Ok(Reply {
            block: Some(text_or(&stderr, "blocked by hook")),
            ..Reply::default()
        });
    }
    let answer = parse(&done.stdout);
    if answer.as_ref().is_ok_and(Reply::refuses) {
        return answer;
    }
    if done.timed_out {
        let secs = timeout.as_secs();
        return Err(Problem::Unreadable(format!("timed out after {secs} s and was killed")));
    }
    match code {
        Some(0) => answer,
        Some(_) if matches!(answer, Err(Problem::Unreadable(_))) => answer,
        Some(code) => Err(Problem::Failed(format!(
            "exited with status {code}: {}",
            snippet(&stderr)
        ))),
        None => Err(Problem::Unreadable(
            "was killed by a signal or could not be waited for".to_owned(),
        )),
    }
}

/// Reads a command's stdout: empty allows; otherwise a JSON object. A whole object is an answer also when a program the hook
/// left behind still holds the stream open; without one, what the hook answered is not known then.
fn parse(stdout: &Captured) -> Result<Reply, Problem> {
    let unreadable = |why: String| Err(Problem::Unreadable(why));
    if stdout.cut {
        return unreadable("stdout is longer than 64 KiB".to_owned());
    }
    let text = spidair_proctree::output::decode(&stdout.bytes);
    let text = text.trim();
    let value = serde_json::from_str::<Value>(text);
    if let Ok(Value::Object(map)) = &value {
        return fields(map).map_err(Problem::Unreadable);
    }
    if stdout.failed {
        return unreadable("stdout could not be read".to_owned());
    }
    if !stdout.closed {
        return unreadable(
            "a program it started still holds its output open (start such a program with `>/dev/null 2>&1`)".to_owned(),
        );
    }
    match value {
        _ if text.is_empty() => Ok(Reply::default()),
        Ok(Value::Array(_)) => unreadable("stdout JSON is not an object".to_owned()),
        Ok(_) => Err(Problem::Failed("stdout JSON is not an object".to_owned())),
        // A line that begins an object is an answer that is broken, or has other text around it.
        Err(e) if text.lines().any(|line| line.trim_start().starts_with('{')) => {
            unreadable(format!("stdout is not JSON: {e}"))
        }
        Err(e) => Err(Problem::Failed(format!("stdout is not JSON: {e}"))),
    }
}

/// The decision fields of an output object. A block or a stop holds whatever the other fields say; without one, a value the
/// protocol does not have is an error.
fn fields(map: &Map<String, Value>) -> Result<Reply, String> {
    let mut reply = Reply::default();
    let mut unknown = None;
    match map.get("continue") {
        Some(Value::Bool(false)) => {
            reply.stop = Some(text(map.get("stopReason")).unwrap_or_else(|| "stopped by hook".to_owned()));
        }
        Some(Value::Bool(true) | Value::Null) | None => {}
        Some(other) => unknown = Some(format!("unknown continue {other}")),
    }
    match map.get("decision") {
        Some(Value::String(word)) if word == "block" => {
            reply.block = Some(text(map.get("reason")).unwrap_or_else(|| "blocked by hook".to_owned()));
        }
        Some(Value::String(word)) if word == "approve" => {}
        Some(Value::Null) | None => {}
        Some(other) => unknown = Some(format!("unknown decision {other}")),
    }
    match map.get("hookSpecificOutput") {
        Some(Value::Object(specific)) => {
            let reason = text(specific.get("permissionDecisionReason"));
            match specific.get("permissionDecision") {
                Some(Value::String(word)) if word == "deny" => {
                    reply.block = Some(reason.unwrap_or_else(|| "denied by hook".to_owned()));
                }
                Some(Value::String(word)) if word == "ask" => {
                    let reason = reason.unwrap_or_else(|| "needs confirmation".to_owned());
                    reply.block = Some(format!(
                        "{reason} (asked for confirmation; no user is present, so denied)"
                    ));
                }
                Some(Value::String(word)) if word == "allow" => {}
                Some(Value::Null) | None => {}
                Some(other) => unknown = Some(format!("unknown permissionDecision {other}")),
            }
            reply.context = text(specific.get("additionalContext"));
        }
        Some(Value::Null) | None => {}
        Some(_) => unknown = Some("hookSpecificOutput is not an object".to_owned()),
    }
    match unknown {
        Some(problem) if !reply.refuses() => Err(problem),
        _ => Ok(reply),
    }
}

/// A non-empty string field.
fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The trimmed text, or `fallback` when it is empty.
fn text_or(text: &str, fallback: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        fallback.to_owned()
    } else {
        text.to_owned()
    }
}

/// The first 200 characters of a stderr, for a report.
fn snippet(stderr: &str) -> String {
    let trimmed = stderr.trim();
    if trimmed.is_empty() {
        return "no stderr".to_owned();
    }
    trimmed.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn captured(stdout: &str) -> Captured {
        Captured {
            bytes: stdout.as_bytes().to_vec(),
            cut: false,
            closed: true,
            failed: false,
        }
    }

    fn out(stdout: &str) -> Result<Reply, Problem> {
        parse(&captured(stdout))
    }

    /// Whether the answer may have been a refusal nobody can read.
    fn unreadable(stdout: &str) -> bool {
        matches!(out(stdout), Err(Problem::Unreadable(_)))
    }

    #[test]
    fn empty_stdout_allows() {
        assert_eq!(out("  \n"), Ok(Reply::default()));
    }

    #[test]
    fn deny_and_ask_block_with_the_reason() {
        let deny = out(r#"{"hookSpecificOutput":{"permissionDecision":"deny","permissionDecisionReason":"no rm"}}"#);
        assert_eq!(deny.unwrap().block.as_deref(), Some("no rm"));
        let ask = out(r#"{"hookSpecificOutput":{"permissionDecision":"ask"}}"#).unwrap();
        assert!(ask.block.unwrap().starts_with("needs confirmation"));
        let allow = out(r#"{"hookSpecificOutput":{"permissionDecision":"allow"}}"#).unwrap();
        assert_eq!(allow, Reply::default());
    }

    #[test]
    fn top_level_block_and_continue_false() {
        let r = out(r#"{"decision":"block","reason":"secret"}"#).unwrap();
        assert_eq!(r.block.as_deref(), Some("secret"));
        let r = out(r#"{"continue":false}"#).unwrap();
        assert_eq!(r.stop.as_deref(), Some("stopped by hook"));
        assert!(r.block.is_none());
        let r = out(r#"{"continue":false,"stopReason":"budget"}"#).unwrap();
        assert_eq!(r.stop.as_deref(), Some("budget"));
    }

    #[test]
    fn additional_context_is_read() {
        let r = out(r#"{"hookSpecificOutput":{"additionalContext":"note"}}"#).unwrap();
        assert_eq!(r.context.as_deref(), Some("note"));
    }

    #[test]
    fn text_that_is_no_answer_is_an_error_of_the_hook_and_a_broken_answer_is_unreadable() {
        for text in ["not json", "[INFO] checked", "true", "\"block\"", "12"] {
            assert!(matches!(out(text), Err(Problem::Failed(_))), "{text}");
        }
        for text in [
            "[1]",
            r#"{"decision":"block","#,
            "checking\n  {\"decision\":\"block\"}",
            r#"{"decision":"block"} done"#,
            r#"{"decision":"maybe"}"#,
            r#"{"decision":true}"#,
            r#"{"continue":"false"}"#,
            r#"{"hookSpecificOutput":{"permissionDecision":"x"}}"#,
            r#"{"hookSpecificOutput":"deny"}"#,
        ] {
            assert!(unreadable(text), "{text}");
        }
        let null = r#"{"continue":null,"decision":null,"hookSpecificOutput":{"permissionDecision":null}}"#;
        assert_eq!(out(null), Ok(Reply::default()));
        assert_eq!(
            out(r#"{"continue":true,"hookSpecificOutput":null}"#),
            Ok(Reply::default())
        );
    }

    #[test]
    fn a_refusal_holds_next_to_a_value_the_protocol_does_not_have() {
        let r = out(r#"{"decision":"block","reason":"no","hookSpecificOutput":{"permissionDecision":"x"}}"#).unwrap();
        assert_eq!(r.block.as_deref(), Some("no"));
        let r = out(r#"{"continue":false,"decision":"maybe"}"#).unwrap();
        assert_eq!(r.stop.as_deref(), Some("stopped by hook"));
        let r = out(r#"{"decision":7,"hookSpecificOutput":{"permissionDecision":"deny"}}"#).unwrap();
        assert_eq!(r.block.as_deref(), Some("denied by hook"));
    }

    #[test]
    fn a_stream_that_is_still_open_or_cut_is_an_answer_only_when_the_object_is_whole() {
        let open = |text: &str| Captured {
            closed: false,
            ..captured(text)
        };
        assert_eq!(parse(&open(r#"{"decision":"approve"}"#)), Ok(Reply::default()));
        assert!(parse(&open(r#"{"decision":"block"}"#)).unwrap().refuses());
        for text in ["", "checked", r#"{"decision":"#] {
            assert!(matches!(parse(&open(text)), Err(Problem::Unreadable(_))), "{text}");
        }
        let cut = Captured {
            cut: true,
            ..captured("checked")
        };
        assert!(matches!(parse(&cut), Err(Problem::Unreadable(_))));
    }

    #[test]
    fn stderr_snippet_is_capped() {
        assert_eq!(snippet("  "), "no stderr");
        assert_eq!(snippet(&"x".repeat(500)).len(), 200);
        assert_eq!(text_or("  ", "fallback"), "fallback");
    }
}
