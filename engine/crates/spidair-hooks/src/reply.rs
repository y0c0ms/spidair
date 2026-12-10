//! What one hook command asked for, and how its exit status and output are read.

use serde_json::{Map, Value};

use crate::process::Finished;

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

/// Reads a finished command (not timed out). `Err` is a non-blocking problem: the turn goes on and it is reported.
pub(crate) fn read(done: &Finished) -> Result<Reply, String> {
    match done.status.and_then(|s| s.code()) {
        Some(0) => parse(&done.stdout),
        Some(2) => Ok(Reply {
            block: Some(text_or(&String::from_utf8_lossy(&done.stderr), "blocked by hook")),
            ..Reply::default()
        }),
        Some(code) => Err(format!(
            "exited with status {code}: {}",
            snippet(&String::from_utf8_lossy(&done.stderr))
        )),
        None => Err("was killed by a signal or could not be waited for".to_owned()),
    }
}

/// Reads a successful command's stdout: empty allows; otherwise a JSON object.
fn parse(stdout: &[u8]) -> Result<Reply, String> {
    let text = String::from_utf8_lossy(stdout);
    let text = text.trim();
    if text.is_empty() {
        return Ok(Reply::default());
    }
    let value: Value = serde_json::from_str(text).map_err(|e| format!("stdout is not JSON: {e}"))?;
    let Value::Object(map) = value else {
        return Err("stdout JSON is not an object".to_owned());
    };
    let mut reply = Reply::default();
    fields(&map, &mut reply)?;
    Ok(reply)
}

/// The decision fields of an output object.
fn fields(map: &Map<String, Value>, reply: &mut Reply) -> Result<(), String> {
    if map.get("continue") == Some(&Value::Bool(false)) {
        reply.stop = Some(text(map.get("stopReason")).unwrap_or_else(|| "stopped by hook".to_owned()));
    }
    match map.get("decision").and_then(Value::as_str) {
        Some("block") => reply.block = Some(text(map.get("reason")).unwrap_or_else(|| "blocked by hook".to_owned())),
        Some("approve") | None => {}
        Some(other) => return Err(format!("unknown decision \"{other}\"")),
    }
    if let Some(specific) = map.get("hookSpecificOutput").and_then(Value::as_object) {
        let reason = text(specific.get("permissionDecisionReason"));
        match specific.get("permissionDecision").and_then(Value::as_str) {
            Some("deny") => reply.block = Some(reason.unwrap_or_else(|| "denied by hook".to_owned())),
            Some("ask") => {
                let reason = reason.unwrap_or_else(|| "needs confirmation".to_owned());
                reply.block = Some(format!(
                    "{reason} (asked for confirmation; no user is present, so denied)"
                ));
            }
            Some("allow") | None => {}
            Some(other) => return Err(format!("unknown permissionDecision \"{other}\"")),
        }
        reply.context = text(specific.get("additionalContext"));
    }
    Ok(())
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

    fn out(stdout: &str) -> Result<Reply, String> {
        parse(stdout.as_bytes())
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
    fn bad_json_and_bad_values_are_errors() {
        assert!(out("not json").unwrap_err().starts_with("stdout is not JSON"));
        assert!(out("[1]").is_err());
        assert!(out(r#"{"decision":"maybe"}"#).is_err());
        assert!(out(r#"{"hookSpecificOutput":{"permissionDecision":"x"}}"#).is_err());
    }

    #[test]
    fn stderr_snippet_is_capped() {
        assert_eq!(snippet("  "), "no stderr");
        assert_eq!(snippet(&"x".repeat(500)).len(), 200);
        assert_eq!(text_or("  ", "fallback"), "fallback");
    }
}
