//! Pi's RPC wire format (`rpc-types.d.ts` in `@earendil-works/pi-coding-agent`): the commands read from stdin, and the
//! response lines written to stdout. Field names and command names are Pi's; a line is one JSON object.

use serde::Deserialize;
use serde_json::{Map, Value};
use spidair_types::{ImageContent, ThinkingLevel};

/// The command names this crate understands: Pi's `RpcCommand["type"]` subset, plus `usage` (the host's provider
/// usage report, see `server::usage`). Keep in step with [`Command`].
pub const COMMANDS: &[&str] = &[
    "prompt",
    "steer",
    "follow_up",
    "abort",
    "get_state",
    "get_messages",
    "set_model",
    "get_available_models",
    "set_thinking_level",
    "cycle_thinking_level",
    "get_available_thinking_levels",
    "get_session_stats",
    "get_last_assistant_text",
    "abort_retry",
    "set_auto_retry",
    "set_auto_compaction",
    "compact",
    "clear_queue",
    "set_steering_mode",
    "set_follow_up_mode",
    "new_session",
    "set_session_name",
    "get_commands",
    "usage",
    "notice",
    "budget",
];

/// A command read from stdin. Every variant has an optional client `id`, echoed in its response.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Command {
    /// Start a run with `message` (or queue it when the agent is busy, per `streaming_behavior`).
    Prompt {
        /// Client id.
        id: Option<String>,
        /// The user message.
        message: String,
        /// Attached images.
        images: Option<Vec<ImageContent>>,
        /// How to deliver the message while a run is streaming.
        streaming_behavior: Option<StreamingBehavior>,
    },
    /// Queue a steering message for the running agent.
    Steer {
        /// Client id.
        id: Option<String>,
        /// The message.
        message: String,
        /// Attached images.
        images: Option<Vec<ImageContent>>,
    },
    /// Queue a follow-up message for after the running agent.
    FollowUp {
        /// Client id.
        id: Option<String>,
        /// The message.
        message: String,
        /// Attached images.
        images: Option<Vec<ImageContent>>,
    },
    /// Abort the running agent.
    Abort {
        /// Client id.
        id: Option<String>,
    },
    /// Report the session state.
    GetState {
        /// Client id.
        id: Option<String>,
    },
    /// Report the conversation messages.
    GetMessages {
        /// Client id.
        id: Option<String>,
    },
    /// Switch the model.
    SetModel {
        /// Client id.
        id: Option<String>,
        /// Provider name.
        provider: String,
        /// Model id within the provider.
        model_id: String,
    },
    /// List the models the user can select.
    GetAvailableModels {
        /// Client id.
        id: Option<String>,
    },
    /// Set the thinking level.
    SetThinkingLevel {
        /// Client id.
        id: Option<String>,
        /// The level.
        level: ThinkingLevel,
    },
    /// Step to the next thinking level.
    CycleThinkingLevel {
        /// Client id.
        id: Option<String>,
    },
    /// List the thinking levels the current model supports.
    GetAvailableThinkingLevels {
        /// Client id.
        id: Option<String>,
    },
    /// Report token and cost totals.
    GetSessionStats {
        /// Client id.
        id: Option<String>,
    },
    /// Report the text of the last assistant message.
    GetLastAssistantText {
        /// Client id.
        id: Option<String>,
    },
    /// Stop a pending automatic retry.
    AbortRetry {
        /// Client id.
        id: Option<String>,
    },
    /// Turn automatic retry on or off.
    SetAutoRetry {
        /// Client id.
        id: Option<String>,
        /// The new setting.
        enabled: bool,
    },
    /// Turn automatic compaction on or off.
    SetAutoCompaction {
        /// Client id.
        id: Option<String>,
        /// The new setting.
        enabled: bool,
    },
    /// Compact the conversation now.
    Compact {
        /// Client id.
        id: Option<String>,
        /// Extra instructions for the summary.
        custom_instructions: Option<String>,
    },
    /// Drop the queued steering and follow-up messages.
    ClearQueue {
        /// Client id.
        id: Option<String>,
    },
    /// Set how queued steering messages are delivered.
    SetSteeringMode {
        /// Client id.
        id: Option<String>,
        /// The mode.
        mode: QueueMode,
    },
    /// Set how queued follow-up messages are delivered.
    SetFollowUpMode {
        /// Client id.
        id: Option<String>,
        /// The mode.
        mode: QueueMode,
    },
    /// Start a new session.
    NewSession {
        /// Client id.
        id: Option<String>,
        /// The parent session file, when forking.
        parent_session: Option<String>,
    },
    /// Name the session.
    SetSessionName {
        /// Client id.
        id: Option<String>,
        /// The name.
        name: String,
    },
    /// List the slash commands, prompt templates and skills.
    GetCommands {
        /// Client id.
        id: Option<String>,
    },
    /// The provider usage report (a spidair command, not in Pi).
    Usage {
        /// Client id.
        id: Option<String>,
    },
    /// Tell the agent `message` without a turn of its own: a hidden notice (a spidair command, not in Pi). A subagent's
    /// parent sends its allocation warning this way.
    Notice {
        /// Client id.
        id: Option<String>,
        /// The notice text.
        message: String,
    },
    /// Set the run's limits to these, at most what its own settings give (a spidair command, not in Pi). A subagent's
    /// parent sends what its allocation has left for the prompt.
    Budget {
        /// Client id.
        id: Option<String>,
        /// Most model turns.
        max_turns: Option<u32>,
        /// Most tokens.
        max_tokens: Option<u64>,
        /// Most dollars.
        max_cost: Option<f64>,
    },
}

/// How a prompt is delivered while the agent streams (Pi's `streamingBehavior`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamingBehavior {
    /// Deliver as a steering message.
    Steer,
    /// Deliver after the run (`followUp`).
    FollowUp,
}

/// How a queue is drained (Pi's `"all" | "one-at-a-time"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueMode {
    /// Deliver every queued message at once.
    All,
    /// Deliver one queued message per turn.
    OneAtATime,
}

impl Command {
    /// The client id, if the command carried one.
    pub fn id(&self) -> Option<&str> {
        let id = match self {
            Self::Prompt { id, .. }
            | Self::Steer { id, .. }
            | Self::FollowUp { id, .. }
            | Self::Abort { id }
            | Self::GetState { id }
            | Self::GetMessages { id }
            | Self::SetModel { id, .. }
            | Self::GetAvailableModels { id }
            | Self::SetThinkingLevel { id, .. }
            | Self::CycleThinkingLevel { id }
            | Self::GetAvailableThinkingLevels { id }
            | Self::GetSessionStats { id }
            | Self::GetLastAssistantText { id }
            | Self::AbortRetry { id }
            | Self::SetAutoRetry { id, .. }
            | Self::SetAutoCompaction { id, .. }
            | Self::Compact { id, .. }
            | Self::ClearQueue { id }
            | Self::SetSteeringMode { id, .. }
            | Self::SetFollowUpMode { id, .. }
            | Self::NewSession { id, .. }
            | Self::SetSessionName { id, .. }
            | Self::GetCommands { id }
            | Self::Usage { id }
            | Self::Notice { id, .. }
            | Self::Budget { id, .. } => id,
        };
        id.as_deref()
    }

    /// The wire name of the command (its `type`).
    pub fn name(&self) -> &'static str {
        match self {
            Self::Prompt { .. } => "prompt",
            Self::Steer { .. } => "steer",
            Self::FollowUp { .. } => "follow_up",
            Self::Abort { .. } => "abort",
            Self::Notice { .. } => "notice",
            Self::Budget { .. } => "budget",
            Self::GetState { .. } => "get_state",
            Self::GetMessages { .. } => "get_messages",
            Self::SetModel { .. } => "set_model",
            Self::GetAvailableModels { .. } => "get_available_models",
            Self::SetThinkingLevel { .. } => "set_thinking_level",
            Self::CycleThinkingLevel { .. } => "cycle_thinking_level",
            Self::GetAvailableThinkingLevels { .. } => "get_available_thinking_levels",
            Self::GetSessionStats { .. } => "get_session_stats",
            Self::GetLastAssistantText { .. } => "get_last_assistant_text",
            Self::AbortRetry { .. } => "abort_retry",
            Self::SetAutoRetry { .. } => "set_auto_retry",
            Self::SetAutoCompaction { .. } => "set_auto_compaction",
            Self::Compact { .. } => "compact",
            Self::ClearQueue { .. } => "clear_queue",
            Self::SetSteeringMode { .. } => "set_steering_mode",
            Self::SetFollowUpMode { .. } => "set_follow_up_mode",
            Self::NewSession { .. } => "new_session",
            Self::SetSessionName { .. } => "set_session_name",
            Self::GetCommands { .. } => "get_commands",
            Self::Usage { .. } => "usage",
        }
    }
}

/// Why a line is not a command. Each case becomes a failure response (see [`ParseError::id`],
/// [`ParseError::command`], [`ParseError::message`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The line is not JSON. Pi answers with command `parse` and no id.
    Json(String),
    /// The `type` names no command we know.
    UnknownType {
        /// Client id, when the line had one.
        id: Option<String>,
        /// The `type` as sent (`undefined` when it is missing).
        name: String,
    },
    /// A known command whose fields do not fit it (missing or mistyped field).
    BadFields {
        /// Client id, when the line had one.
        id: Option<String>,
        /// The command name.
        command: String,
        /// What is wrong with the fields.
        reason: String,
    },
}

impl ParseError {
    /// The client id to echo, if any.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Json(_) => None,
            Self::UnknownType { id, .. } | Self::BadFields { id, .. } => id.as_deref(),
        }
    }

    /// The command name to report.
    pub fn command(&self) -> &str {
        match self {
            Self::Json(_) => "parse",
            Self::UnknownType { name, .. } => name,
            Self::BadFields { command, .. } => command,
        }
    }

    /// The error text for the failure response.
    pub fn message(&self) -> String {
        match self {
            Self::Json(reason) => format!("Failed to parse command: {reason}"),
            Self::UnknownType { name, .. } => format!("Unknown command: {name}"),
            Self::BadFields { reason, .. } => reason.clone(),
        }
    }
}

/// Parses one stdin line into a command.
pub fn parse_line(line: &str) -> Result<Command, ParseError> {
    let value: Value = serde_json::from_str(line).map_err(|e| ParseError::Json(e.to_string()))?;
    let id = value.get("id").and_then(Value::as_str).map(str::to_owned);
    let name = match value.get("type") {
        Some(Value::String(name)) => name.clone(),
        Some(other) => other.to_string(),
        None => "undefined".to_owned(),
    };
    if !COMMANDS.contains(&name.as_str()) {
        return Err(ParseError::UnknownType { id, name });
    }
    serde_json::from_value(value).map_err(|e| ParseError::BadFields {
        id,
        command: name,
        reason: e.to_string(),
    })
}

/// A success response: `{"id"?, "type":"response", "command", "success":true, "data"?}`.
pub fn success(id: Option<&str>, command: &str, data: Option<Value>) -> Value {
    let mut map = response(id, command);
    map.insert("success".to_owned(), Value::Bool(true));
    if let Some(data) = data {
        map.insert("data".to_owned(), data);
    }
    Value::Object(map)
}

/// A failure response: `{"id"?, "type":"response", "command", "success":false, "error"}`.
pub fn failure(id: Option<&str>, command: &str, message: &str) -> Value {
    let mut map = response(id, command);
    map.insert("success".to_owned(), Value::Bool(false));
    map.insert("error".to_owned(), Value::String(message.to_owned()));
    Value::Object(map)
}

/// One output line: the compact JSON of `value` and a newline.
pub fn to_line(value: &Value) -> String {
    format!("{value}\n")
}

fn response(id: Option<&str>, command: &str) -> Map<String, Value> {
    let mut map = Map::new();
    if let Some(id) = id {
        map.insert("id".to_owned(), Value::String(id.to_owned()));
    }
    map.insert("type".to_owned(), Value::String("response".to_owned()));
    map.insert("command".to_owned(), Value::String(command.to_owned()));
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// One line per command the protocol lists, with its wire name.
    const LISTED: [(&str, &str); 26] = [
        (r#"{"type":"prompt","message":"hi"}"#, "prompt"),
        (r#"{"type":"steer","message":"hi"}"#, "steer"),
        (r#"{"type":"follow_up","message":"hi"}"#, "follow_up"),
        (r#"{"type":"abort"}"#, "abort"),
        (r#"{"type":"get_state"}"#, "get_state"),
        (r#"{"type":"get_messages"}"#, "get_messages"),
        (r#"{"type":"set_model","provider":"p","modelId":"m"}"#, "set_model"),
        (r#"{"type":"get_available_models"}"#, "get_available_models"),
        (r#"{"type":"set_thinking_level","level":"high"}"#, "set_thinking_level"),
        (r#"{"type":"cycle_thinking_level"}"#, "cycle_thinking_level"),
        (
            r#"{"type":"get_available_thinking_levels"}"#,
            "get_available_thinking_levels",
        ),
        (r#"{"type":"get_session_stats"}"#, "get_session_stats"),
        (r#"{"type":"get_last_assistant_text"}"#, "get_last_assistant_text"),
        (r#"{"type":"abort_retry"}"#, "abort_retry"),
        (r#"{"type":"set_auto_retry","enabled":true}"#, "set_auto_retry"),
        (
            r#"{"type":"set_auto_compaction","enabled":false}"#,
            "set_auto_compaction",
        ),
        (r#"{"type":"compact"}"#, "compact"),
        (r#"{"type":"clear_queue"}"#, "clear_queue"),
        (
            r#"{"type":"set_steering_mode","mode":"one-at-a-time"}"#,
            "set_steering_mode",
        ),
        (r#"{"type":"set_follow_up_mode","mode":"all"}"#, "set_follow_up_mode"),
        (r#"{"type":"new_session"}"#, "new_session"),
        (r#"{"type":"set_session_name","name":"n"}"#, "set_session_name"),
        (r#"{"type":"get_commands"}"#, "get_commands"),
        (r#"{"type":"usage"}"#, "usage"),
        (r#"{"type":"notice","message":"hi"}"#, "notice"),
        (r#"{"type":"budget","maxTokens":500}"#, "budget"),
    ];

    #[test]
    fn every_listed_command_parses() {
        assert_eq!(LISTED.len(), COMMANDS.len());
        for (line, name) in LISTED {
            let command = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:?}"));
            assert_eq!(command.name(), name, "{line}");
            assert!(COMMANDS.contains(&name));
        }
    }

    #[test]
    fn optional_fields_default_to_none() {
        let Ok(Command::Prompt {
            id,
            message,
            images,
            streaming_behavior,
        }) = parse_line(r#"{"type":"prompt","message":"hi"}"#)
        else {
            panic!("prompt expected");
        };
        assert_eq!((id, message.as_str()), (None, "hi"));
        assert_eq!((images, streaming_behavior), (None, None));

        let Ok(Command::Compact {
            custom_instructions, ..
        }) = parse_line(r#"{"type":"compact"}"#)
        else {
            panic!("compact expected");
        };
        assert_eq!(custom_instructions, None);
    }

    #[test]
    fn optional_fields_are_read_when_present() {
        let line = r#"{"id":"7","type":"prompt","message":"hi","streamingBehavior":"followUp",
            "images":[{"type":"image","data":"QUJD","mimeType":"image/png"}]}"#;
        let Ok(command) = parse_line(line) else {
            panic!("prompt expected")
        };
        assert_eq!(command.id(), Some("7"));
        let Command::Prompt {
            images,
            streaming_behavior,
            ..
        } = command
        else {
            panic!("prompt expected");
        };
        assert_eq!(streaming_behavior, Some(StreamingBehavior::FollowUp));
        let images = images.unwrap_or_default();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].mime_type, "image/png");

        let Ok(Command::SetThinkingLevel { level, .. }) =
            parse_line(r#"{"type":"set_thinking_level","level":"xhigh"}"#)
        else {
            panic!("set_thinking_level expected");
        };
        assert_eq!(level, ThinkingLevel::Xhigh);
    }

    #[test]
    fn set_model_reads_camel_case_fields() {
        let Ok(Command::SetModel { provider, model_id, .. }) =
            parse_line(r#"{"type":"set_model","provider":"anthropic","modelId":"claude"}"#)
        else {
            panic!("set_model expected");
        };
        assert_eq!((provider.as_str(), model_id.as_str()), ("anthropic", "claude"));
    }

    #[test]
    fn id_is_kept_on_every_command_kind() {
        for (line, name) in LISTED {
            let with_id = line.replacen('{', r#"{"id":"a","#, 1);
            let command = parse_line(&with_id).unwrap_or_else(|e| panic!("{with_id}: {e:?}"));
            assert_eq!(command.id(), Some("a"), "{name}");
            let command = parse_line(line).unwrap_or_else(|e| panic!("{line}: {e:?}"));
            assert_eq!(command.id(), None, "{name}");
        }
    }

    #[test]
    fn invalid_json_is_a_parse_error() {
        let Err(error) = parse_line("{not json") else {
            panic!("error expected")
        };
        assert!(matches!(error, ParseError::Json(_)));
        assert_eq!(error.command(), "parse");
        assert_eq!(error.id(), None);
        assert!(error.message().starts_with("Failed to parse command: "));
    }

    #[test]
    fn unknown_type_keeps_its_name_and_id() {
        let Err(error) = parse_line(r#"{"id":"9","type":"bash","command":"ls"}"#) else {
            panic!("error expected")
        };
        assert_eq!(error.id(), Some("9"));
        assert_eq!(error.command(), "bash");
        assert_eq!(error.message(), "Unknown command: bash");
    }

    #[test]
    fn missing_type_is_unknown_undefined() {
        let Err(error) = parse_line(r#"{"message":"hi"}"#) else {
            panic!("error expected")
        };
        assert_eq!(error.command(), "undefined");
        assert_eq!(error.message(), "Unknown command: undefined");
    }

    #[test]
    fn missing_required_field_is_a_bad_fields_error() {
        let Err(error) = parse_line(r#"{"id":"3","type":"prompt"}"#) else {
            panic!("error expected")
        };
        assert!(matches!(error, ParseError::BadFields { .. }));
        assert_eq!(error.id(), Some("3"));
        assert_eq!(error.command(), "prompt");
        assert!(error.message().contains("message"), "{}", error.message());
    }

    #[test]
    fn mistyped_field_is_a_bad_fields_error() {
        let Err(error) = parse_line(r#"{"type":"set_auto_retry","enabled":"yes"}"#) else {
            panic!("error expected")
        };
        assert!(matches!(error, ParseError::BadFields { .. }));
    }

    #[test]
    fn success_has_pi_shape() {
        let value = success(Some("1"), "get_state", Some(json!({"isStreaming": false})));
        assert_eq!(
            value,
            json!({"id": "1", "type": "response", "command": "get_state", "success": true,
                   "data": {"isStreaming": false}})
        );
        assert_eq!(
            success(None, "abort", None),
            json!({"type": "response", "command": "abort", "success": true})
        );
    }

    #[test]
    fn failure_has_pi_shape() {
        assert_eq!(
            failure(Some("2"), "prompt", "boom"),
            json!({"id": "2", "type": "response", "command": "prompt", "success": false, "error": "boom"})
        );
    }

    #[test]
    fn id_and_data_are_omitted_when_absent() {
        let line = to_line(&failure(None, "parse", "Failed to parse command: x"));
        assert!(!line.contains("\"id\""), "{line}");
        assert!(!line.contains("\"data\""), "{line}");
        let line = to_line(&success(None, "abort", None));
        assert!(!line.contains("\"id\""), "{line}");
        assert!(!line.contains("\"data\""), "{line}");
    }

    #[test]
    fn to_line_is_compact_json_with_newline() {
        let line = to_line(&json!({"type": "response", "success": true}));
        assert!(line.ends_with('\n'));
        assert_eq!(line.matches('\n').count(), 1);
        assert!(!line.contains(": "));
        let back: Value = serde_json::from_str(line.trim_end()).unwrap_or(Value::Null);
        assert_eq!(back["success"], true);
    }
}
