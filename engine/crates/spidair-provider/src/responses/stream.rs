//! The Responses stream as assistant events (Pi's `processResponsesStream`). An output item opens a thinking, text or
//! tool call block at its output index; its deltas fill the block and `output_item.done` closes it, with a reasoning
//! item kept whole as the block's signature (replayed on the next request). `response.completed` and
//! `response.incomplete` set the stop reason and the usage; `error` and `response.failed` end the stream with their
//! message, as the chat completions stream does.

use serde_json::Value;
use spidair_types::{AssistantEvent, StopReason, ToolCall, Usage};

use super::input::{PROVIDER_LEVEL, encode_text_signature};
use crate::convert::parse_arguments;
use crate::http::{Cx, Handler};
use crate::sse::SseEvent;

/// An output item being streamed, and the block it fills.
#[derive(Clone)]
struct Slot {
    output_index: u64,
    content_index: usize,
    kind: Kind,
}

/// What an open output item is, with the text it has streamed so far. A reasoning summary part that ended is a
/// paragraph: the blank line that separates it from the next part goes out with that part's first delta, so the text
/// is the summary's parts joined by blank lines, as Pi keeps it.
#[derive(Clone)]
enum Kind {
    Thinking {
        text: String,
        paragraph: bool,
    },
    Text(String),
    /// A function call, with the raw JSON arguments so far.
    Tool(String),
}

/// The kind of block a delta event fills (Pi's `getSlot` checks it).
#[derive(Clone, Copy)]
enum Want {
    Thinking,
    Text,
    Args,
}

/// Turns Responses events into assistant events.
#[derive(Clone)]
pub(crate) struct Stream {
    /// The configuration update effort of the request, recorded on the message (Pi's `providerThinkingLevel`).
    provider_level: Option<String>,
    /// The items being streamed.
    slots: Vec<Slot>,
    /// Blocks opened so far: the content index of the next one.
    blocks: usize,
    /// A `response.completed`, `response.incomplete` or `response.failed` was seen.
    terminal: bool,
}

impl Stream {
    pub(crate) fn new(provider_level: Option<String>) -> Self {
        Self {
            provider_level,
            slots: Vec::new(),
            blocks: 0,
            terminal: false,
        }
    }

    fn position(&self, output_index: Option<u64>) -> Option<usize> {
        self.slots.iter().position(|s| Some(s.output_index) == output_index)
    }

    /// Opens the block of the output item `item` at `output_index`, unless it is open already. Items of other kinds
    /// (`web_search_call`, ...) have no block.
    fn open(&mut self, cx: &mut Cx, output_index: u64, item: &Value) -> Option<usize> {
        if let Some(pos) = self.position(Some(output_index)) {
            return Some(pos);
        }
        let content_index = self.blocks;
        let (kind, event) = match item["type"].as_str()? {
            "reasoning" => (
                Kind::Thinking {
                    text: String::new(),
                    paragraph: false,
                },
                AssistantEvent::ThinkingStart { content_index },
            ),
            "message" => (Kind::Text(String::new()), AssistantEvent::TextStart { content_index }),
            "function_call" => (
                Kind::Tool(item["arguments"].as_str().unwrap_or_default().to_owned()),
                AssistantEvent::ToolCallStart {
                    content_index,
                    id: call_id(item),
                    name: item["name"].as_str().unwrap_or_default().to_owned(),
                },
            ),
            _ => return None,
        };
        cx.emit(event);
        self.blocks += 1;
        self.slots.push(Slot {
            output_index,
            content_index,
            kind,
        });
        Some(self.slots.len() - 1)
    }

    /// A delta of the item at `output_index`, when that item is of the kind the event fills.
    fn delta(&mut self, cx: &mut Cx, output_index: Option<u64>, delta: &str, want: Want) {
        let Some(pos) = self.position(output_index) else {
            return;
        };
        let slot = &mut self.slots[pos];
        let content_index = slot.content_index;
        let event = match (&mut slot.kind, want) {
            (Kind::Thinking { text, paragraph }, Want::Thinking) => {
                let mut full = String::new();
                if *paragraph {
                    full.push_str("\n\n");
                    *paragraph = false;
                }
                full.push_str(delta);
                text.push_str(&full);
                AssistantEvent::ThinkingDelta {
                    content_index,
                    delta: full,
                }
            }
            (Kind::Text(text), Want::Text) => {
                text.push_str(delta);
                AssistantEvent::TextDelta {
                    content_index,
                    delta: delta.to_owned(),
                }
            }
            (Kind::Tool(args), Want::Args) => {
                args.push_str(delta);
                AssistantEvent::ToolCallDelta {
                    content_index,
                    delta: delta.to_owned(),
                }
            }
            _ => return,
        };
        cx.emit(event);
    }

    fn event(&mut self, ev: &Value, cx: &mut Cx) -> Result<(), String> {
        let output_index = ev["output_index"].as_u64();
        match ev["type"].as_str().unwrap_or_default() {
            "response.created" => {
                if let Some(id) = ev["response"]["id"].as_str() {
                    cx.msg().response_id = Some(id.to_owned());
                }
            }
            "response.output_item.added" => {
                if let Some(index) = output_index {
                    self.open(cx, index, &ev["item"]);
                }
            }
            "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
                self.delta(
                    cx,
                    output_index,
                    ev["delta"].as_str().unwrap_or_default(),
                    Want::Thinking,
                );
            }
            "response.reasoning_summary_part.done" => self.part_done(output_index),
            "response.output_text.delta" | "response.refusal.delta" => {
                self.delta(cx, output_index, ev["delta"].as_str().unwrap_or_default(), Want::Text);
            }
            "response.function_call_arguments.delta" => {
                self.delta(cx, output_index, ev["delta"].as_str().unwrap_or_default(), Want::Args);
            }
            "response.function_call_arguments.done" => self.arguments_done(cx, output_index, ev["arguments"].as_str()),
            "response.output_item.done" => {
                if let Some(index) = output_index {
                    self.done(cx, index, &ev["item"]);
                }
            }
            "response.completed" | "response.incomplete" => self.finalize(cx, &ev["response"]),
            "response.failed" => {
                self.terminal = true;
                return Err(failed_message(&ev["response"]));
            }
            "error" => {
                let message = ev["message"].as_str().map_or_else(|| ev.to_string(), str::to_owned);
                return Err(match ev["code"].as_str() {
                    Some(code) => format!("Error Code {code}: {message}"),
                    None => message,
                });
            }
            _ => {}
        }
        Ok(())
    }

    /// The end of a reasoning summary part: the next text of the summary starts a new paragraph.
    fn part_done(&mut self, output_index: Option<u64>) {
        if let Some(pos) = self.position(output_index)
            && let Kind::Thinking { text, paragraph } = &mut self.slots[pos].kind
        {
            *paragraph = !text.is_empty();
        }
    }

    /// The final arguments of a function call that streamed: the rest of them goes out as one delta.
    fn arguments_done(&mut self, cx: &mut Cx, output_index: Option<u64>, arguments: Option<&str>) {
        let Some(pos) = self.position(output_index) else {
            return;
        };
        let slot = &mut self.slots[pos];
        let (Kind::Tool(args), Some(arguments)) = (&mut slot.kind, arguments) else {
            return;
        };
        let rest = arguments.strip_prefix(args.as_str()).unwrap_or_default().to_owned();
        arguments.clone_into(args);
        let content_index = slot.content_index;
        if !rest.is_empty() {
            cx.emit(AssistantEvent::ToolCallDelta {
                content_index,
                delta: rest,
            });
        }
    }

    /// `output_item.done`: the item is complete. Its text is the item's (when no delta came), and a reasoning item is
    /// kept whole as the signature.
    fn done(&mut self, cx: &mut Cx, output_index: u64, item: &Value) {
        let Some(pos) = self.open(cx, output_index, item) else {
            return;
        };
        let Slot {
            content_index, kind, ..
        } = self.slots.remove(pos);
        match kind {
            Kind::Thinking { text, .. } => {
                let summary = joined_text(&item["summary"], "text");
                let content = joined_text(&item["content"], "text");
                if text.is_empty()
                    && let Some(full) = [summary, content].into_iter().find(|t| !t.is_empty())
                {
                    cx.emit(AssistantEvent::ThinkingDelta {
                        content_index,
                        delta: full,
                    });
                }
                cx.emit(AssistantEvent::ThinkingEnd {
                    content_index,
                    thinking_signature: Some(item.to_string()),
                    redacted: None,
                });
            }
            Kind::Text(text) => {
                let full = output_text(item);
                if text.is_empty() && !full.is_empty() {
                    cx.emit(AssistantEvent::TextDelta {
                        content_index,
                        delta: full,
                    });
                }
                cx.emit(AssistantEvent::TextEnd {
                    content_index,
                    text_signature: Some(encode_text_signature(
                        item["id"].as_str().unwrap_or_default(),
                        item["phase"].as_str(),
                    )),
                });
            }
            Kind::Tool(args) => {
                let arguments = item["arguments"].as_str().filter(|a| !a.is_empty()).unwrap_or(&args);
                let rest = arguments.strip_prefix(args.as_str()).unwrap_or_default().to_owned();
                if !rest.is_empty() {
                    cx.emit(AssistantEvent::ToolCallDelta {
                        content_index,
                        delta: rest,
                    });
                }
                let (parsed, error) = parse_arguments(arguments);
                let mut tool_call = ToolCall::new(call_id(item), item["name"].as_str().unwrap_or_default(), parsed);
                tool_call.arguments_error = error;
                cx.emit(AssistantEvent::ToolCallEnd {
                    content_index,
                    tool_call,
                });
            }
        }
    }

    /// `response.completed` / `response.incomplete`: the stop reason, the usage and the response id.
    fn finalize(&mut self, cx: &mut Cx, response: &Value) {
        self.terminal = true;
        if let Some(id) = response["id"].as_str() {
            cx.msg().response_id = Some(id.to_owned());
        }
        if response["usage"].is_object() {
            cx.usage(usage(&response["usage"]));
        }
        let status = response["status"].as_str();
        let reason = response["incomplete_details"]["reason"].as_str();
        let (stop, error) = stop_reason(status, reason);
        let msg = cx.msg();
        msg.raw_stop_reason = match (status, reason) {
            (Some(s), Some(r)) => Some(format!("{s}.{r}")),
            (Some(s), None) => Some(s.to_owned()),
            (None, _) => None,
        };
        let calls = msg.tool_calls().next().is_some() || self.slots.iter().any(|s| matches!(s.kind, Kind::Tool(_)));
        msg.stop_reason = if stop == StopReason::Stop && calls {
            StopReason::ToolUse
        } else {
            stop
        };
        if error.is_some() {
            msg.error_message = error;
        }
    }
}

impl Handler for Stream {
    fn on_event(&mut self, ev: SseEvent, cx: &mut Cx) -> Result<(), String> {
        let data = ev.data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let event: Value =
            serde_json::from_str(data).map_err(|e| format!("Could not parse event: {e}; data={data}"))?;
        self.event(&event, cx)
    }

    fn finish(&mut self, cx: &mut Cx) -> Result<(), String> {
        if let Some(level) = &self.provider_level {
            cx.msg()
                .extra
                .insert(PROVIDER_LEVEL.to_owned(), Value::String(level.clone()));
        }
        if !self.terminal {
            return Err("OpenAI Responses stream ended before a terminal response event".to_owned());
        }
        let msg = cx.msg();
        if msg.stop_reason == StopReason::Error {
            return Err(msg
                .error_message
                .clone()
                .unwrap_or_else(|| "Provider returned an error stop reason".to_owned()));
        }
        if msg.stop_reason == StopReason::ToolUse && self.slots.iter().any(|s| matches!(s.kind, Kind::Tool(_))) {
            return Err("OpenAI Responses stream completed with an unfinished tool call".to_owned());
        }
        Ok(())
    }
}

/// The text of a message item: its output text and refusals, in order (Pi's `item.content` joined).
fn output_text(item: &Value) -> String {
    item["content"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let key = if c["type"] == "output_text" { "text" } else { "refusal" };
            c[key].as_str().unwrap_or_default()
        })
        .collect()
}

/// The id of a function call as the message keeps it: `call_id|item_id` (the item id is omitted when the item has none).
fn call_id(item: &Value) -> String {
    let call = item["call_id"].as_str().unwrap_or_default();
    match item["id"].as_str() {
        Some(id) => format!("{call}|{id}"),
        None => call.to_owned(),
    }
}

/// The `key` text of each part of a reasoning summary or content list, joined by blank lines (Pi's `join("\n\n")`).
fn joined_text(parts: &Value, key: &str) -> String {
    parts
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p[key].as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Pi's `mapStopReason`, with the response's own incomplete reason kept in the message.
fn stop_reason(status: Option<&str>, reason: Option<&str>) -> (StopReason, Option<String>) {
    match status {
        None | Some("completed" | "in_progress" | "queued") => (StopReason::Stop, None),
        Some("incomplete") => match reason {
            Some("max_output_tokens") => (StopReason::Length, None),
            Some(r) => (StopReason::Error, Some(format!("Response incomplete: {r}"))),
            None => (
                StopReason::Error,
                Some("Response incomplete without a provider reason".to_owned()),
            ),
        },
        Some("failed" | "cancelled") => (StopReason::Error, None),
        Some(other) => (StopReason::Error, Some(format!("Unhandled response status: {other}"))),
    }
}

/// Pi's error text for a `response.failed`: the error's code and message, else the incomplete reason.
fn failed_message(response: &Value) -> String {
    if response["error"].is_object() {
        return format!(
            "{}: {}",
            response["error"]["code"].as_str().unwrap_or("unknown"),
            response["error"]["message"].as_str().unwrap_or("no message")
        );
    }
    match response["incomplete_details"]["reason"].as_str() {
        Some(reason) => format!("incomplete: {reason}"),
        None => "Unknown error (no error details in response)".to_owned(),
    }
}

/// Pi's usage of a response: cached and cache-write tokens are counted out of `input_tokens`.
fn usage(u: &Value) -> Usage {
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let cached = n(&u["input_tokens_details"]["cached_tokens"]);
    let written = n(&u["input_tokens_details"]["cache_write_tokens"]);
    Usage {
        input: n(&u["input_tokens"]).saturating_sub(cached + written),
        output: n(&u["output_tokens"]),
        cache_read: cached,
        cache_write: written,
        reasoning: Some(n(&u["output_tokens_details"]["reasoning_tokens"])),
        total_tokens: n(&u["total_tokens"]),
        ..Usage::default()
    }
}
