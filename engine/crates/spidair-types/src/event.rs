//! Agent events for the UI, print mode and extensions (Pi's `AgentEvent`, plus background jobs).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::message::{Message, ToolResultMessage};
use crate::stream::AssistantEvent;
use crate::tool::ToolOutput;
use crate::usage::StopReason;
use crate::wait::RequestWait;

/// What the agent loop reports while it runs.
///
/// `message_update` carries only the streaming event, not the message so far: listeners that show the message in
/// progress keep an [`crate::AssistantAccumulator`] fed from `message_start` and the updates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum AgentEvent {
    /// A run (one prompt until the agent is idle) started.
    AgentStart,
    /// The run ended; `messages` are the messages it added.
    AgentEnd {
        /// Messages added during the run.
        messages: Vec<Message>,
    },
    /// The run settled: the agent is idle and nothing started after its `agent_end`. Emitted right after `AgentEnd`,
    /// under the same lock, so every listener sees the same decision.
    AgentSettled {
        /// The run's last assistant message stopped with `aborted` (see [`run_aborted`]).
        aborted: bool,
    },
    /// A turn (one model response and its tool calls) started.
    TurnStart,
    /// The turn ended.
    TurnEnd {
        /// The assistant message of the turn.
        message: Box<Message>,
        /// Results of its tool calls.
        tool_results: Vec<ToolResultMessage>,
    },
    /// A message started (user, assistant, tool result, custom).
    MessageStart {
        /// The message (empty for an assistant message about to stream).
        message: Box<Message>,
    },
    /// The streaming assistant message changed.
    MessageUpdate {
        /// The provider event.
        assistant_message_event: AssistantEvent,
    },
    /// The model request of the turn was refused and waits before it is sent again: a usage window that is used up, or a
    /// refusal that may pass. The run goes on. Sent again when the next try is refused too.
    RequestWait {
        /// Why, and until when.
        wait: RequestWait,
    },
    /// The wait of [`AgentEvent::RequestWait`] is over.
    RequestWaitEnd {
        /// The request was answered and the turn goes on; false when the wait was aborted or given up.
        resumed: bool,
        /// How long it waited, in ms of the wall clock.
        waited_ms: u64,
    },
    /// A message is complete.
    MessageEnd {
        /// The final message.
        message: Box<Message>,
    },
    /// A tool call started running.
    ToolExecutionStart {
        /// Call id.
        tool_call_id: String,
        /// Tool name.
        tool_name: String,
        /// Call arguments.
        args: Value,
    },
    /// A running tool reported partial output.
    ToolExecutionUpdate {
        /// Call id.
        tool_call_id: String,
        /// Tool name.
        tool_name: String,
        /// The output so far.
        partial_result: ToolOutput,
    },
    /// A tool call finished (for a background call: when its receipt was returned).
    ToolExecutionEnd {
        /// Call id.
        tool_call_id: String,
        /// Tool name.
        tool_name: String,
        /// The result (`result.is_error` for failures).
        result: ToolOutput,
        /// How long the call ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    /// A tool call moved to the background.
    JobStarted {
        /// Job id.
        job_id: String,
        /// The call that started it.
        tool_call_id: String,
        /// What runs (the receipt).
        summary: String,
        /// The file the job's output is written to while it runs (`None` when it writes none).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        log: Option<PathBuf>,
    },
    /// A background job's output changed: its last non-empty line, as far as the job has got.
    JobProgress {
        /// Job id.
        job_id: String,
        /// The last line of the output so far (cut to a fixed length).
        last_line: String,
    },
    /// The process of a background job started with this id.
    JobPid {
        /// Job id.
        job_id: String,
        /// The process id.
        pid: u32,
    },
    /// A background job finished: its result (`result.is_error` for a failure), its exit code when the process
    /// exited with one, and whether the agent or the operator cancelled it (a cancelled job's result is an error too).
    JobFinished {
        /// Job id.
        job_id: String,
        /// Its result.
        result: ToolOutput,
        /// The process's exit code, when it exited (a cancelled or timed-out one may have none).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        /// Whether the job was cancelled, not failed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        cancelled: bool,
    },
    /// The agent compacted its conversation during a run (the overflow retry, or the threshold check after a response).
    /// The conversation is already the compacted one when this is heard, so a listener that shows the context reads
    /// the agent's messages then.
    Compacted,
    /// What is queued for the run (Pi's `queue_update`): the texts of the steering and follow-up messages, in queue
    /// order. Sent whenever a message is queued or leaves a queue.
    QueueUpdate {
        /// Steering messages waiting for the next request.
        steering: Vec<String>,
        /// Follow-up messages waiting for the run to end.
        follow_up: Vec<String>,
    },
    /// Blocks the provider refused are replaced by notes (see the `repair` module). The indices are the messages' in the
    /// conversation the agent sends; the host records the repairs in the session, so every later build applies them.
    SessionRepairs {
        /// The repairs, in order.
        repairs: Vec<crate::repair::RepairSpec>,
    },
    /// The conversation from message `first_kept` on is kept and everything before it is replaced by `summary` (a local
    /// summary, made without a model call). The host records it as a compaction, so every later build starts there.
    SessionCompaction {
        /// Index of the first message kept after the summary.
        first_kept: usize,
        /// The summary text.
        summary: String,
    },
    /// The messages from index `first` on are left out of the conversation: a new prompt the provider refused (its
    /// response included) is not kept. The host drops them from the session, so no later build sends them.
    SessionDrop {
        /// Index of the first dropped message.
        first: usize,
    },
}

/// A run was aborted when its last assistant message stopped with `aborted` (the engine's abort path).
#[must_use]
pub fn run_aborted(messages: &[Message]) -> bool {
    messages
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) => Some(a.stop_reason == StopReason::Aborted),
            _ => None,
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{AssistantMessage, UserMessage};
    use serde_json::json;

    #[test]
    fn events_serialise_with_pi_names() {
        let user = Message::User(UserMessage {
            timestamp: 1,
            ..UserMessage::new("hi")
        });
        let cases = [
            (AgentEvent::AgentStart, json!({"type": "agent_start"})),
            (
                AgentEvent::MessageEnd {
                    message: Box::new(user.clone()),
                },
                json!({"type": "message_end", "message": {"role": "user", "content": [{"type": "text", "text": "hi"}], "timestamp": 1}}),
            ),
            (
                AgentEvent::MessageUpdate {
                    assistant_message_event: AssistantEvent::Start,
                },
                json!({"type": "message_update", "assistantMessageEvent": {"type": "start"}}),
            ),
            (
                AgentEvent::ToolExecutionStart {
                    tool_call_id: "c".into(),
                    tool_name: "bash".into(),
                    args: json!({}),
                },
                json!({"type": "tool_execution_start", "toolCallId": "c", "toolName": "bash", "args": {}}),
            ),
            (
                AgentEvent::JobStarted {
                    job_id: "job-1".into(),
                    tool_call_id: "c".into(),
                    summary: "sleep".into(),
                    log: None,
                },
                json!({"type": "job_started", "jobId": "job-1", "toolCallId": "c", "summary": "sleep"}),
            ),
            (
                AgentEvent::JobProgress {
                    job_id: "job-1".into(),
                    last_line: "tick 3".into(),
                },
                json!({"type": "job_progress", "jobId": "job-1", "lastLine": "tick 3"}),
            ),
            (
                AgentEvent::JobFinished {
                    job_id: "job-1".into(),
                    result: ToolOutput::text("ok"),
                    exit_code: None,
                    cancelled: false,
                },
                json!({"type": "job_finished", "jobId": "job-1", "result": {"content": [{"type": "text", "text": "ok"}], "isError": false}}),
            ),
            (
                AgentEvent::TurnEnd {
                    message: Box::new(user),
                    tool_results: vec![],
                },
                json!({"type": "turn_end", "message": {"role": "user", "content": [{"type": "text", "text": "hi"}], "timestamp": 1}, "toolResults": []}),
            ),
        ];
        for (ev, want) in cases {
            assert_eq!(serde_json::to_value(&ev).unwrap(), want);
            assert_eq!(serde_json::from_value::<AgentEvent>(want).unwrap(), ev);
        }
    }

    #[test]
    fn a_run_is_aborted_when_its_last_assistant_message_was() {
        let assistant = |stop: StopReason| {
            Message::Assistant(AssistantMessage {
                stop_reason: stop,
                ..Default::default()
            })
        };
        assert!(run_aborted(&[
            assistant(StopReason::Stop),
            assistant(StopReason::Aborted)
        ]));
        assert!(!run_aborted(&[
            assistant(StopReason::Aborted),
            assistant(StopReason::Stop)
        ]));
        assert!(!run_aborted(&[]));
    }
}
