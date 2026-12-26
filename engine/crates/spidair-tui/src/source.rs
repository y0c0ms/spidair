//! Event sources that drive the UI without an agent: a scripted demo run and replayed Pi sessions.
//!
//! Both produce the [`AgentEvent`] sequence a live run emits: `agent_start`, user message, then per turn
//! `turn_start`, the assistant message streamed as small deltas, tool executions (bash with partial output) and
//! their result messages, `turn_end`, and finally `agent_end` with the run's messages.
//!
//! A session being *opened* (a resume, an opened file, a branch) is not a run: it is history, and [`history_events`]
//! gives its messages as the few events that draw them, with no deltas and no reveal to catch up with.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use spidair_types::{
    AgentEvent, AssistantEvent, AssistantMessage, ContentBlock, Error, Message, Result, StopReason, ThinkingContent,
    ToolCall, ToolOutput, ToolResultMessage, UserMessage, blocks_text,
};
use unicode_segmentation::UnicodeSegmentation;

/// Graphemes per streamed text, thinking or tool-argument delta.
const DELTA_GRAPHEMES: usize = 12;
/// At most this many partial-output updates per bash call.
const BASH_UPDATES: usize = 8;

/// A realistic scripted run for UI development: each event with the pause to wait before showing it.
///
/// Covers thinking, markdown text (heading, list, code block, inline code, link), streamed tool calls, a `bash`
/// call with multi-line partial output, a `read` call returning an image, and a background job.
pub fn demo_script() -> Vec<(Duration, AgentEvent)> {
    let mut r = Replay::default();
    r.push(Message::User(UserMessage {
        timestamp: 1_000,
        ..UserMessage::new("What is in this repo? Also show me the logo, and run the tests.")
    }));
    r.push(assistant(
        vec![
            thinking("The user wants an overview. List the crates first, then read the logo, then start the tests."),
            ContentBlock::text("Let me look at the workspace first."),
            call(
                "call-ls",
                "bash",
                json!({"command": "ls -1 crates && wc -l crates/*/src/lib.rs"}),
            ),
            call("call-logo", "read", json!({"path": "docs/logo.png"})),
        ],
        StopReason::ToolUse,
    ));
    r.push(result("call-ls", "bash", vec![ContentBlock::text(BASH_OUTPUT)]));
    r.push(result(
        "call-logo",
        "read",
        vec![
            ContentBlock::text("Read image file [image/png]"),
            ContentBlock::image(PIXEL_PNG, "image/png"),
        ],
    ));
    r.push(assistant(
        vec![call(
            "call-test",
            "bash",
            json!({"command": "cargo nextest run", "background": true}),
        )],
        StopReason::ToolUse,
    ));
    r.push(result(
        "call-test",
        "bash",
        vec![ContentBlock::text("Started job job-1: cargo nextest run")],
    ));
    r.events.push(AgentEvent::JobStarted {
        job_id: "job-1".into(),
        tool_call_id: "call-test".into(),
        summary: "cargo nextest run".into(),
        log: None,
    });
    r.events.push(AgentEvent::JobFinished {
        job_id: "job-1".into(),
        result: ToolOutput::text("Summary: 42 tests run: 42 passed, 0 skipped"),
        exit_code: Some(0),
        cancelled: false,
    });
    r.push(assistant(vec![ContentBlock::text(SUMMARY_MD)], StopReason::Stop));
    r.finish().into_iter().map(|ev| (pause_before(&ev), ev)).collect()
}

/// Turns a recorded Pi session (JSONL) into the events a live run would have produced.
///
/// Only `message` entries are replayed, in file order (all branches); system messages are skipped. Assistant
/// messages are streamed as small deltas, tool results become tool executions plus their result message. The demo
/// plays a recording this way; a session being *opened* is history instead (see [`history_events`]).
pub fn replay_session(jsonl: &str) -> Result<Vec<AgentEvent>> {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(rename = "type")]
        kind: String,
        message: Option<Message>,
    }
    let mut replay = Replay::default();
    for (n, line) in jsonl.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let entry: Entry = serde_json::from_str(line).map_err(|e| Error::Session(format!("line {}: {e}", n + 1)))?;
        if let ("message", Some(message)) = (entry.kind.as_str(), entry.message) {
            replay.push(message);
        }
    }
    Ok(replay.finish())
}

/// The events that show one recorded message of a session's branch: a tool result's execution first (the tool card and
/// the todo widget read it), then its `message_end`.
///
/// There are no streamed deltas here, unlike [`replay_session`]: history is drawn as it was, and the operator's 64 MB
/// session would otherwise need 900,000 events and a reveal animation per text, all of it before the first frame.
/// Nothing else is needed to draw a message: [`Transcript::message_end`](crate::transcript) builds a text, a thinking
/// block and the tool cards from the message itself.
pub fn history_events(message: Message, out: &mut Vec<AgentEvent>) {
    if let Message::ToolResult(t) = &message {
        out.push(AgentEvent::ToolExecutionEnd {
            tool_call_id: t.tool_call_id.clone(),
            tool_name: t.tool_name.clone(),
            result: ToolOutput {
                content: t.content.clone(),
                details: t.details.clone(),
                is_error: t.is_error,
            },
            duration_ms: t.duration_ms,
        });
    }
    out.push(AgentEvent::MessageEnd {
        message: Box::new(message),
    });
}

/// The events of a conversation given as messages (a session's context after `/tree`, or a branch shown at once).
///
/// The same messages [`replay_session`] yields events for, without its streamed deltas: see [`history_events`].
pub fn replay_messages(messages: impl IntoIterator<Item = Message>) -> Vec<AgentEvent> {
    let mut events = Vec::new();
    for message in messages {
        history_events(message, &mut events);
    }
    events
}

/// A session file read as it grows: the `message` entries of its complete lines become the events of
/// [`history_events`], in file order. Another entry, or a line that is not JSON, gives none. A line still being written
/// (no newline yet) waits for the next read.
#[derive(Debug, Clone)]
pub struct SessionTail {
    path: PathBuf,
    /// Bytes read so far, up to and including the last newline.
    offset: u64,
}

impl SessionTail {
    /// A tail of the session file at `path`; the first [`SessionTail::read`] reads it from its start.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path, offset: 0 }
    }

    /// Appends to `out` the events of what the file gained since the last read (none while it does not exist yet).
    /// Returns true when the file is shorter than what was read before, so it was replaced: then `out` holds the whole
    /// file again, and the caller starts its view over.
    pub fn read(&mut self, out: &mut Vec<AgentEvent>) -> bool {
        let Ok(mut file) = File::open(&self.path) else {
            return false;
        };
        let Ok(len) = file.metadata().map(|m| m.len()) else {
            return false;
        };
        let rewound = len < self.offset;
        if rewound {
            self.offset = 0;
        }
        if len <= self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return rewound;
        }
        // The new bytes only: `take` bounds the read to what the file gained, so a long session is not read again.
        let mut chunk = Vec::new();
        if file.by_ref().take(len - self.offset).read_to_end(&mut chunk).is_err() {
            return rewound;
        }
        let complete = chunk.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        for line in String::from_utf8_lossy(&chunk[..complete]).lines() {
            history_line(line, out);
        }
        self.offset += u64::try_from(complete).unwrap_or(0);
        rewound
    }
}

/// The history events of one session line: a `message` entry gives its message (see [`history_events`]).
fn history_line(line: &str, out: &mut Vec<AgentEvent>) {
    #[derive(Deserialize)]
    struct Entry {
        #[serde(rename = "type")]
        kind: String,
        message: Option<Message>,
    }
    let Ok(entry) = serde_json::from_str::<Entry>(line) else {
        return;
    };
    if let ("message", Some(message)) = (entry.kind.as_str(), entry.message) {
        history_events(message, out);
    }
}

/// Builds the event sequence from messages, tracking the open run and turn.
#[derive(Default)]
struct Replay {
    events: Vec<AgentEvent>,
    /// Messages of the open run.
    run: Option<Vec<Message>>,
    /// The open turn: its assistant message and the tool results so far.
    turn: Option<(AssistantMessage, Vec<ToolResultMessage>)>,
    /// Arguments of the tool calls seen, by call id.
    args: HashMap<String, Value>,
}

impl Replay {
    fn push(&mut self, message: Message) {
        match &message {
            Message::System(_) => return,
            Message::User(_) => {
                self.end_run();
                self.start_run();
            }
            Message::Assistant(a) => {
                self.end_turn();
                if self.run.is_none() {
                    self.start_run();
                }
                self.events.push(AgentEvent::TurnStart);
                self.stream(a);
                self.turn = Some((a.clone(), Vec::new()));
            }
            Message::ToolResult(t) => {
                self.execute(t);
                if let Some((_, results)) = &mut self.turn {
                    results.push(t.clone());
                }
            }
            _ => {}
        }
        if !matches!(message, Message::Assistant(_)) {
            self.events.push(AgentEvent::MessageStart {
                message: Box::new(message.clone()),
            });
        }
        if let Some(run) = &mut self.run {
            run.push(message.clone());
        }
        self.events.push(AgentEvent::MessageEnd {
            message: Box::new(message),
        });
    }

    fn start_run(&mut self) {
        self.events.push(AgentEvent::AgentStart);
        self.run = Some(Vec::new());
    }

    fn end_turn(&mut self) {
        if let Some((message, tool_results)) = self.turn.take() {
            self.events.push(AgentEvent::TurnEnd {
                message: Box::new(Message::Assistant(message)),
                tool_results,
            });
        }
    }

    fn end_run(&mut self) {
        self.end_turn();
        if let Some(messages) = self.run.take() {
            self.events.push(AgentEvent::AgentEnd { messages });
        }
    }

    fn finish(mut self) -> Vec<AgentEvent> {
        self.end_run();
        self.events
    }

    /// `message_start` with the empty message, then the provider events that build `a`.
    fn stream(&mut self, a: &AssistantMessage) {
        let empty = AssistantMessage {
            content: Vec::new(),
            stop_reason: StopReason::Pending,
            ..a.clone()
        };
        self.events.push(AgentEvent::MessageStart {
            message: Box::new(Message::Assistant(empty)),
        });
        let mut updates = vec![AssistantEvent::Start];
        for (i, block) in a.content.iter().enumerate() {
            updates.extend(block_events(i, block));
            if let ContentBlock::ToolCall(c) = block {
                self.args.insert(c.id.clone(), c.arguments.clone());
            }
        }
        let message = Box::new(a.clone());
        updates.push(match a.stop_reason {
            reason @ (StopReason::Error | StopReason::Aborted) => AssistantEvent::Error {
                reason,
                message,
                retryable: false,
            },
            reason => AssistantEvent::Done { reason, message },
        });
        self.events
            .extend(updates.into_iter().map(|e| AgentEvent::MessageUpdate {
                assistant_message_event: e,
            }));
    }

    /// The tool execution that produced `t`; bash output arrives line by line first.
    fn execute(&mut self, t: &ToolResultMessage) {
        let (id, name) = (t.tool_call_id.clone(), t.tool_name.clone());
        let args = self.args.get(&id).cloned().unwrap_or_else(|| json!({}));
        self.events.push(AgentEvent::ToolExecutionStart {
            tool_call_id: id.clone(),
            tool_name: name.clone(),
            args,
        });
        if name == "bash" {
            let text = blocks_text(&t.content);
            let lines: Vec<&str> = text.lines().collect();
            let step = lines.len().div_ceil(BASH_UPDATES).max(1);
            for end in (step..lines.len()).step_by(step) {
                self.events.push(AgentEvent::ToolExecutionUpdate {
                    tool_call_id: id.clone(),
                    tool_name: name.clone(),
                    partial_result: ToolOutput::text(lines[..end].join("\n")),
                });
            }
        }
        self.events.push(AgentEvent::ToolExecutionEnd {
            tool_call_id: id,
            tool_name: name,
            result: ToolOutput {
                content: t.content.clone(),
                details: t.details.clone(),
                is_error: t.is_error,
            },
            duration_ms: t.duration_ms,
        });
    }
}

/// The provider events that stream block `i`.
fn block_events(i: usize, block: &ContentBlock) -> Vec<AssistantEvent> {
    let content_index = i;
    match block {
        ContentBlock::Text(t) => std::iter::once(AssistantEvent::TextStart { content_index })
            .chain(
                deltas(&t.text)
                    .into_iter()
                    .map(|delta| AssistantEvent::TextDelta { content_index, delta }),
            )
            .chain([AssistantEvent::TextEnd {
                content_index,
                text_signature: t.text_signature.clone(),
            }])
            .collect(),
        ContentBlock::Thinking(t) => std::iter::once(AssistantEvent::ThinkingStart { content_index })
            .chain(
                deltas(&t.thinking)
                    .into_iter()
                    .map(|delta| AssistantEvent::ThinkingDelta { content_index, delta }),
            )
            .chain([AssistantEvent::ThinkingEnd {
                content_index,
                thinking_signature: t.thinking_signature.clone(),
                redacted: t.redacted,
            }])
            .collect(),
        ContentBlock::ToolCall(c) => std::iter::once(AssistantEvent::ToolCallStart {
            content_index,
            id: c.id.clone(),
            name: c.name.clone(),
        })
        .chain(
            deltas(&c.arguments.to_string())
                .into_iter()
                .map(|delta| AssistantEvent::ToolCallDelta { content_index, delta }),
        )
        .chain([AssistantEvent::ToolCallEnd {
            content_index,
            tool_call: c.clone(),
        }])
        .collect(),
        ContentBlock::Image(_) | ContentBlock::Other(_) => Vec::new(),
    }
}

/// `text` cut into chunks of [`DELTA_GRAPHEMES`] graphemes.
fn deltas(text: &str) -> Vec<String> {
    let graphemes: Vec<&str> = text.graphemes(true).collect();
    graphemes.chunks(DELTA_GRAPHEMES).map(<[&str]>::concat).collect()
}

/// A one-turn run answering `prompt` with an echo of it, for the demo app's fake agent.
pub fn echo_run(prompt: &str) -> Vec<(Duration, AgentEvent)> {
    let mut r = Replay::default();
    r.push(Message::User(UserMessage::new(prompt)));
    let reply = format!("You said:\n\n> {}", prompt.replace('\n', "\n> "));
    r.push(assistant(vec![ContentBlock::text(reply)], StopReason::Stop));
    r.finish().into_iter().map(|ev| (pause_before(&ev), ev)).collect()
}

/// How long the demo waits before showing `ev` (the pauses of [`demo_script`]).
pub fn pause_before(ev: &AgentEvent) -> Duration {
    Duration::from_millis(match ev {
        AgentEvent::MessageUpdate { .. } => 25,
        AgentEvent::ToolExecutionUpdate { .. } => 150,
        AgentEvent::ToolExecutionEnd { .. } => 300,
        AgentEvent::JobFinished { .. } => 1500,
        _ => 80,
    })
}

fn assistant(content: Vec<ContentBlock>, stop_reason: StopReason) -> Message {
    Message::Assistant(AssistantMessage {
        content,
        api: "anthropic-messages".into(),
        provider: "anthropic".into(),
        model: "claude-demo".into(),
        stop_reason,
        timestamp: 2_000,
        ..AssistantMessage::default()
    })
}

fn thinking(text: &str) -> ContentBlock {
    ContentBlock::Thinking(ThinkingContent {
        thinking: text.into(),
        ..ThinkingContent::default()
    })
}

fn call(id: &str, name: &str, arguments: Value) -> ContentBlock {
    ContentBlock::ToolCall(ToolCall::new(id, name, arguments))
}

fn result(id: &str, name: &str, content: Vec<ContentBlock>) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: name.into(),
        content,
        timestamp: 3_000,
        duration_ms: Some(40),
        ..ToolResultMessage::default()
    })
}

const BASH_OUTPUT: &str = "spidair\nspidair-agent\nspidair-provider\nspidair-session\nspidair-tools\nspidair-tui\n\
spidair-types\n    1 crates/spidair-agent/src/lib.rs\n    1 crates/spidair-provider/src/lib.rs\n\
   33 crates/spidair-types/src/lib.rs\n   36 total";

/// A 1x1 PNG.
const PIXEL_PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

const SUMMARY_MD: &str = r"## Workspace overview

The engine is a Cargo workspace with **seven crates**:

- `spidair-types`: the shared contract (messages, events)
- `spidair-tui`: this terminal UI
- `spidair-agent`, `spidair-provider`, `spidair-tools`: still stubs

The logo is a single pixel. All **42 tests** passed in the background job:

```sh
cargo nextest run
# Summary: 42 tests run: 42 passed
```

See [the design notes](https://example.com/docs/engine/LEAN-CORE.md) for the plan.";

#[cfg(test)]
mod tests {
    use super::*;
    use spidair_types::TextContent;

    fn kinds(events: &[AgentEvent]) -> Vec<String> {
        events
            .iter()
            .map(|e| match e {
                AgentEvent::MessageUpdate {
                    assistant_message_event: a,
                } => serde_json::to_value(a).unwrap()["type"].as_str().unwrap().to_owned(),
                e => serde_json::to_value(e).unwrap()["type"].as_str().unwrap().to_owned(),
            })
            .collect()
    }

    /// The streamed text deltas of the message, joined.
    fn streamed_text(events: &[AgentEvent]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::MessageUpdate {
                    assistant_message_event: AssistantEvent::TextDelta { delta, .. },
                } => Some(delta.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn demo_covers_a_full_run() {
        let script = demo_script();
        let events: Vec<AgentEvent> = script.iter().map(|(_, e)| e.clone()).collect();
        let k = kinds(&events);
        assert_eq!(k.first().map(String::as_str), Some("agent_start"));
        assert_eq!(k.last().map(String::as_str), Some("agent_end"));
        for want in [
            "thinking_start",
            "thinking_delta",
            "thinking_end",
            "text_delta",
            "toolcall_start",
            "toolcall_delta",
            "toolcall_end",
            "tool_execution_start",
            "tool_execution_update",
            "tool_execution_end",
            "job_started",
            "job_finished",
            "turn_end",
            "done",
        ] {
            assert!(k.iter().any(|x| x == want), "missing {want}");
        }
        assert!(k.iter().filter(|x| *x == "text_delta").count() > 20);
        assert!(streamed_text(&events).contains("```sh\ncargo nextest run"));
        let image = events.iter().any(|e| {
            matches!(e, AgentEvent::ToolExecutionEnd { result, .. }
                if result.content.iter().any(|b| matches!(b, ContentBlock::Image(_))))
        });
        assert!(image, "read result carries an image");
        assert!(script.iter().all(|(d, _)| *d <= Duration::from_secs(2)));
    }

    #[test]
    fn bash_output_streams_line_by_line() {
        let updates: Vec<String> = demo_script()
            .into_iter()
            .filter_map(|(_, e)| match e {
                AgentEvent::ToolExecutionUpdate { partial_result, .. } => Some(blocks_text(&partial_result.content)),
                _ => None,
            })
            .collect();
        assert!(updates.len() >= 2 && updates.len() <= BASH_UPDATES);
        assert!(
            updates
                .windows(2)
                .all(|w| w[1].starts_with(&w[0]) && w[1].len() > w[0].len())
        );
        assert!(BASH_OUTPUT.starts_with(&updates[0]));
        // Every update stops at the end of a line.
        assert!(updates.iter().all(|u| {
            BASH_OUTPUT
                .strip_prefix(u.as_str())
                .is_some_and(|rest| rest.starts_with('\n'))
        }));
    }

    #[test]
    fn errors_become_error_events_and_runs_close() {
        let mut failed = AssistantMessage {
            stop_reason: StopReason::Error,
            ..AssistantMessage::default()
        };
        failed.content.push(ContentBlock::Text(TextContent::default()));
        let mut r = Replay::default();
        r.push(Message::Assistant(failed));
        r.push(Message::User(UserMessage::new("again")));
        let k = kinds(&r.finish());
        assert_eq!(k[..4], ["agent_start", "turn_start", "message_start", "start"]);
        assert!(k.contains(&"error".to_owned()));
        assert_eq!(k.iter().filter(|x| *x == "agent_end").count(), 2);
    }

    #[test]
    fn bad_jsonl_names_the_line() {
        let err = replay_session("{\"type\":\"session\"}\n\nnot json").unwrap_err();
        assert!(err.to_string().contains("line 3"), "{err}");
    }
}
