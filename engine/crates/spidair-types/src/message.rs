//! Messages: Pi's LLM roles (`user`, `assistant`, `toolResult`, `system`) and the coding-agent roles
//! (`bashExecution`, `custom`, `branchSummary`, `compactionSummary`).
//!
//! Every struct keeps fields it does not know in `extra`, and [`Message::Other`] keeps whole messages of unknown
//! roles, so a session written by a newer Pi reads and writes back without loss.

use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::content::{ContentBlock, ToolCall, blocks_text};
use crate::usage::{StopReason, Usage};

/// Fields a struct does not model, kept for round-trips.
pub type Extra = Map<String, Value>;

/// The `extra` key an assistant message carries when sesync brought it over from another tool's session; its value is
/// that tool (`claude`, `omp`, ...). Such a message's thinking and provider signatures were made for another conversation
/// (a different system prompt and tool list), so the provider never replays them ([`AssistantMessage::is_imported`]).
pub const IMPORTED_FROM: &str = "importedFrom";

/// Prefix of the user message a compaction summary becomes (Pi's `COMPACTION_SUMMARY_PREFIX`).
pub const COMPACTION_SUMMARY_PREFIX: &str =
    "The conversation history before this point was compacted into the following summary:\n\n<summary>\n";
/// Suffix of the compaction summary message.
pub const COMPACTION_SUMMARY_SUFFIX: &str = "\n</summary>";
/// Prefix of the user message a branch summary becomes (Pi's `BRANCH_SUMMARY_PREFIX`).
pub const BRANCH_SUMMARY_PREFIX: &str =
    "The following is a summary of a branch that this conversation came back from:\n\n<summary>\n";
/// Suffix of the branch summary message.
pub const BRANCH_SUMMARY_SUFFIX: &str = "</summary>";

/// Content that Pi stores either as a plain string or as blocks; both forms round-trip unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum UserContent {
    /// A plain string.
    Text(String),
    /// Text and image blocks.
    Blocks(Vec<ContentBlock>),
}

impl Default for UserContent {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

impl UserContent {
    /// The content as blocks (a string becomes one text block).
    pub fn to_blocks(&self) -> Vec<ContentBlock> {
        match self {
            Self::Text(t) => vec![ContentBlock::text(t.clone())],
            Self::Blocks(b) => b.clone(),
        }
    }

    /// The text of the content (text blocks joined with newlines).
    pub fn text(&self) -> String {
        match self {
            Self::Text(t) => t.clone(),
            Self::Blocks(b) => blocks_text(b),
        }
    }
}

impl From<&str> for UserContent {
    fn from(s: &str) -> Self {
        Self::Text(s.to_owned())
    }
}

impl From<String> for UserContent {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}

impl From<Vec<ContentBlock>> for UserContent {
    fn from(b: Vec<ContentBlock>) -> Self {
        Self::Blocks(b)
    }
}

/// A message from the user.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    /// Text or text/image blocks.
    pub content: UserContent,
    /// Unix time in ms.
    pub timestamp: u64,
    /// Unknown fields (e.g. `attribution`).
    #[serde(flatten)]
    pub extra: Extra,
}

impl UserMessage {
    /// A user message with `content`, stamped now. Text is stored as one text block, the way Pi stores a typed
    /// prompt (`normalizePromptInput`); only old sessions and hand-built messages keep the plain string form.
    pub fn new(content: impl Into<UserContent>) -> Self {
        let content = match content.into() {
            UserContent::Text(text) => UserContent::Blocks(vec![ContentBlock::text(text)]),
            blocks @ UserContent::Blocks(_) => blocks,
        };
        Self {
            content,
            timestamp: crate::ids::now_ms(),
            extra: Extra::new(),
        }
    }
}

/// A system message (Pi stores the current system prompt sections as one).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SystemMessage {
    /// Text or text blocks.
    pub content: UserContent,
    /// Unix time in ms.
    pub timestamp: u64,
    /// Unknown fields (`sections`, `toolsAdded`, `toolsRemoved`, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// A model response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    /// Text, thinking and tool call blocks.
    pub content: Vec<ContentBlock>,
    /// Wire API, e.g. `anthropic-messages`.
    pub api: String,
    /// Provider name, e.g. `anthropic`.
    pub provider: String,
    /// Requested model id.
    pub model: String,
    /// Model id the provider reported, when it differs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_model: Option<String>,
    /// Provider response id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    /// Token usage and cost.
    #[serde(default)]
    pub usage: Usage,
    /// Why the response stopped.
    pub stop_reason: StopReason,
    /// Error text when `stop_reason` is `error` or `aborted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    /// The provider's own stop reason string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_stop_reason: Option<String>,
    /// Thinking level of the request (`off` ... `max`), as a string so new levels never fail parsing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// The version of the fixed request settings the request was sent with (the effort and thinking settings that do not
    /// change between requests of a session). A resumed session whose last request has another version, or none, gets
    /// one different request (see `spidair_provider::request_settings`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_settings: Option<String>,
    /// Unix time in ms.
    pub timestamp: u64,
    /// How long the response took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Unknown fields (`diagnostics`, `providerThinkingLevel`, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

impl AssistantMessage {
    /// The tool calls of the response, in order.
    pub fn tool_calls(&self) -> impl Iterator<Item = &ToolCall> {
        self.content.iter().filter_map(ContentBlock::as_tool_call)
    }

    /// The text of the response (text blocks joined with newlines).
    pub fn text(&self) -> String {
        blocks_text(&self.content)
    }

    /// Whether sesync brought the message over from another tool's session (see [`IMPORTED_FROM`]).
    pub fn is_imported(&self) -> bool {
        self.extra.contains_key(IMPORTED_FROM)
    }
}

/// The result of one tool call.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultMessage {
    /// Id of the call this answers.
    pub tool_call_id: String,
    /// Name of the tool.
    pub tool_name: String,
    /// Text and image blocks.
    pub content: Vec<ContentBlock>,
    /// Tool specific data for the UI (not sent to the model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// True when the tool failed.
    #[serde(default)]
    pub is_error: bool,
    /// Unix time in ms.
    pub timestamp: u64,
    /// How long the tool ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Unknown fields (`usage`, `nestedCalls`, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// A `!command` the user ran in the shell (coding-agent role `bashExecution`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BashExecutionMessage {
    /// The command line.
    pub command: String,
    /// Combined output (possibly truncated).
    pub output: String,
    /// Exit code; absent when the command did not finish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// True when the user cancelled the command.
    #[serde(default)]
    pub cancelled: bool,
    /// True when `output` was truncated.
    #[serde(default)]
    pub truncated: bool,
    /// Where the full output was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_output_path: Option<String>,
    /// Why the full output could not be saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_output_error: Option<String>,
    /// Unix time in ms.
    pub timestamp: u64,
    /// True for `!!command`: shown, but not sent to the model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_from_context: Option<bool>,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

impl BashExecutionMessage {
    /// The user message text the model sees (Pi's `bashExecutionToText`).
    pub fn to_text(&self) -> String {
        let mut text = format!("Ran `{}`\n", self.command);
        if self.output.is_empty() {
            text.push_str("(no output)");
        } else {
            let _ = write!(text, "```\n{}\n```", self.output);
        }
        if self.cancelled {
            text.push_str("\n\n(command cancelled)");
        } else if let Some(code) = self.exit_code.filter(|c| *c != 0) {
            let _ = write!(text, "\n\nCommand exited with code {code}");
        }
        if self.truncated {
            let note = match (&self.full_output_path, &self.full_output_error) {
                (Some(p), _) => format!("Output truncated. Full output: {p}"),
                (None, Some(e)) => format!("Output truncated. Could not save the full output: {e}"),
                (None, None) => "Output truncated".to_owned(),
            };
            let _ = write!(text, "\n\n[{note}]");
        }
        text
    }
}

/// A message injected by an extension (coding-agent role `custom`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomMessage {
    /// Extension defined kind, e.g. `subagent_supervisor_request`.
    pub custom_type: String,
    /// Text or blocks sent to the model.
    pub content: UserContent,
    /// True when the UI shows it.
    #[serde(default)]
    pub display: bool,
    /// Extension data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// Unix time in ms.
    pub timestamp: u64,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Summary of an abandoned branch (coding-agent role `branchSummary`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchSummaryMessage {
    /// The summary text.
    pub summary: String,
    /// Entry id the branch left from (`null` in JSON when unknown).
    #[serde(default)]
    pub from_id: Option<String>,
    /// Unix time in ms.
    pub timestamp: u64,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Summary of compacted history (coding-agent role `compactionSummary`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionSummaryMessage {
    /// The summary text.
    pub summary: String,
    /// Context tokens before compaction.
    #[serde(default)]
    pub tokens_before: u64,
    /// Unix time in ms.
    pub timestamp: u64,
    /// Unknown fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Any message of a conversation (Pi's `AgentMessage`), tagged by `role`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
#[expect(
    clippy::large_enum_variant,
    reason = "assistant messages are the common case; boxing costs every read"
)]
pub enum Message {
    /// `user`
    User(UserMessage),
    /// `assistant`
    Assistant(AssistantMessage),
    /// `toolResult`
    ToolResult(ToolResultMessage),
    /// `system`
    System(SystemMessage),
    /// `bashExecution`
    BashExecution(BashExecutionMessage),
    /// `custom`
    Custom(CustomMessage),
    /// `branchSummary`
    BranchSummary(BranchSummaryMessage),
    /// `compactionSummary`
    CompactionSummary(CompactionSummaryMessage),
    /// A message of a role this crate does not know (or of a known role whose fields do not parse), kept
    /// verbatim; it never reaches the model.
    #[serde(untagged)]
    Other(Value),
}

impl Message {
    /// The `role` string.
    pub fn role(&self) -> &str {
        match self {
            Self::User(_) => "user",
            Self::Assistant(_) => "assistant",
            Self::ToolResult(_) => "toolResult",
            Self::System(_) => "system",
            Self::BashExecution(_) => "bashExecution",
            Self::Custom(_) => "custom",
            Self::BranchSummary(_) => "branchSummary",
            Self::CompactionSummary(_) => "compactionSummary",
            Self::Other(v) => v.get("role").and_then(Value::as_str).unwrap_or(""),
        }
    }

    /// Unix time in ms (0 when an unknown message has none).
    pub fn timestamp(&self) -> u64 {
        match self {
            Self::User(m) => m.timestamp,
            Self::Assistant(m) => m.timestamp,
            Self::ToolResult(m) => m.timestamp,
            Self::System(m) => m.timestamp,
            Self::BashExecution(m) => m.timestamp,
            Self::Custom(m) => m.timestamp,
            Self::BranchSummary(m) => m.timestamp,
            Self::CompactionSummary(m) => m.timestamp,
            Self::Other(v) => v.get("timestamp").and_then(Value::as_u64).unwrap_or(0),
        }
    }

    /// The message as the model sees it (Pi's `convertToLlm` for one message): coding-agent roles become user
    /// messages; `None` for messages the model never sees (`!!` commands, unknown roles).
    pub fn to_llm(&self) -> Option<Self> {
        let user = |content: Vec<ContentBlock>, timestamp| {
            Some(Self::User(UserMessage {
                content: UserContent::Blocks(content),
                timestamp,
                extra: Extra::new(),
            }))
        };
        match self {
            Self::User(_) | Self::Assistant(_) | Self::ToolResult(_) | Self::System(_) => Some(self.clone()),
            Self::BashExecution(m) if m.exclude_from_context == Some(true) => None,
            Self::BashExecution(m) => user(vec![ContentBlock::text(m.to_text())], m.timestamp),
            Self::Custom(m) => user(m.content.to_blocks(), m.timestamp),
            Self::BranchSummary(m) => user(
                vec![ContentBlock::text(format!(
                    "{BRANCH_SUMMARY_PREFIX}{}{BRANCH_SUMMARY_SUFFIX}",
                    m.summary
                ))],
                m.timestamp,
            ),
            Self::CompactionSummary(m) => user(
                vec![ContentBlock::text(format!(
                    "{COMPACTION_SUMMARY_PREFIX}{}{COMPACTION_SUMMARY_SUFFIX}",
                    m.summary
                ))],
                m.timestamp,
            ),
            Self::Other(_) => None,
        }
    }
}

/// The messages as the model sees them (Pi's `convertToLlm`).
pub fn convert_to_llm(messages: &[Message]) -> Vec<Message> {
    messages.iter().filter_map(Message::to_llm).collect()
}

impl From<UserMessage> for Message {
    fn from(m: UserMessage) -> Self {
        Self::User(m)
    }
}

impl From<AssistantMessage> for Message {
    fn from(m: AssistantMessage) -> Self {
        Self::Assistant(m)
    }
}

impl From<ToolResultMessage> for Message {
    fn from(m: ToolResultMessage) -> Self {
        Self::ToolResult(m)
    }
}
