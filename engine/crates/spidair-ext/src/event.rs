//! Host event names and payloads, with their Pi wire names.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Name of a host event delivered to extensions. Serialized as its `snake_case` wire name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventName {
    /// A session started (`session_start`).
    SessionStart,
    /// A session is shutting down (`session_shutdown`).
    SessionShutdown,
    /// The session tree changed (`session_tree`).
    SessionTree,
    /// The conversation moved to another session file in this process: `/new`, `/fork`, `/clone`, `/resume` (`session_switch`).
    SessionSwitch,
    /// About to compact the session (`session_before_compact`).
    SessionBeforeCompact,
    /// The session was compacted (`session_compact`).
    SessionCompact,
    /// User input arrived (`input`).
    Input,
    /// The editor was submitted (`editor_submit`).
    EditorSubmit,
    /// Text was pasted into the editor (`editor_paste`).
    EditorPaste,
    /// About to start an agent run (`before_agent_start`).
    BeforeAgentStart,
    /// An agent run started (`agent_start`).
    AgentStart,
    /// An agent run ended (`agent_end`).
    AgentEnd,
    /// The agent settled after its run (`agent_settled`).
    AgentSettled,
    /// A turn started (`turn_start`).
    TurnStart,
    /// A turn ended (`turn_end`).
    TurnEnd,
    /// A message started (`message_start`).
    MessageStart,
    /// A message was updated while streaming (`message_update`).
    MessageUpdate,
    /// A message ended (`message_end`).
    MessageEnd,
    /// A tool call is about to run (`tool_call`).
    ToolCall,
    /// A tool call produced a result (`tool_result`).
    ToolResult,
    /// A tool execution started (`tool_execution_start`).
    ToolExecutionStart,
    /// A tool execution ended (`tool_execution_end`).
    ToolExecutionEnd,
    /// The context is being built for a request (`context`).
    Context,
    /// About to send a provider request (`before_provider_request`).
    BeforeProviderRequest,
    /// A model was selected (`model_select`).
    ModelSelect,
    /// A thinking level was selected (`thinking_level_select`).
    ThinkingLevelSelect,
    /// A UI prompt started (`ui_prompt_start`).
    UiPromptStart,
    /// A UI prompt ended (`ui_prompt_end`).
    UiPromptEnd,
}

impl EventName {
    /// Every event name, in declaration order.
    pub const ALL: [EventName; 28] = [
        EventName::SessionStart,
        EventName::SessionShutdown,
        EventName::SessionTree,
        EventName::SessionSwitch,
        EventName::SessionBeforeCompact,
        EventName::SessionCompact,
        EventName::Input,
        EventName::EditorSubmit,
        EventName::EditorPaste,
        EventName::BeforeAgentStart,
        EventName::AgentStart,
        EventName::AgentEnd,
        EventName::AgentSettled,
        EventName::TurnStart,
        EventName::TurnEnd,
        EventName::MessageStart,
        EventName::MessageUpdate,
        EventName::MessageEnd,
        EventName::ToolCall,
        EventName::ToolResult,
        EventName::ToolExecutionStart,
        EventName::ToolExecutionEnd,
        EventName::Context,
        EventName::BeforeProviderRequest,
        EventName::ModelSelect,
        EventName::ThinkingLevelSelect,
        EventName::UiPromptStart,
        EventName::UiPromptEnd,
    ];

    /// The Pi wire name of this event (`snake_case`).
    pub const fn as_str(self) -> &'static str {
        match self {
            EventName::SessionStart => "session_start",
            EventName::SessionShutdown => "session_shutdown",
            EventName::SessionTree => "session_tree",
            EventName::SessionSwitch => "session_switch",
            EventName::SessionBeforeCompact => "session_before_compact",
            EventName::SessionCompact => "session_compact",
            EventName::Input => "input",
            EventName::EditorSubmit => "editor_submit",
            EventName::EditorPaste => "editor_paste",
            EventName::BeforeAgentStart => "before_agent_start",
            EventName::AgentStart => "agent_start",
            EventName::AgentEnd => "agent_end",
            EventName::AgentSettled => "agent_settled",
            EventName::TurnStart => "turn_start",
            EventName::TurnEnd => "turn_end",
            EventName::MessageStart => "message_start",
            EventName::MessageUpdate => "message_update",
            EventName::MessageEnd => "message_end",
            EventName::ToolCall => "tool_call",
            EventName::ToolResult => "tool_result",
            EventName::ToolExecutionStart => "tool_execution_start",
            EventName::ToolExecutionEnd => "tool_execution_end",
            EventName::Context => "context",
            EventName::BeforeProviderRequest => "before_provider_request",
            EventName::ModelSelect => "model_select",
            EventName::ThinkingLevelSelect => "thinking_level_select",
            EventName::UiPromptStart => "ui_prompt_start",
            EventName::UiPromptEnd => "ui_prompt_end",
        }
    }

    /// Looks up an event by its wire name. Returns `None` for unknown names.
    pub fn parse(name: &str) -> Option<EventName> {
        EventName::ALL.into_iter().find(|event| event.as_str() == name)
    }
}

/// A host event with its JSON payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostEvent {
    /// Which event this is.
    pub name: EventName,
    /// The event payload as JSON.
    pub payload: Value,
}

impl HostEvent {
    /// Creates an event from its name and payload.
    pub fn new(name: EventName, payload: Value) -> Self {
        Self { name, payload }
    }
}
