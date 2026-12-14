//! Port of `feedback/index.ts` (the `feedback` extension). Hand-finished from the converter's output (ext-port v3).
//!
//! The model reports harness friction with the `feedback` tool. Each report is appended to the feedback file, and the
//! same report is handed to the host as `Effect::FileIssue`. The host does the Forgejo calls and reads the token itself,
//! so the token never reaches this crate. `/feedback` lists the last reports.
//!
//! Host inputs (README.md has the list): the config, the feedback file path, the clock, the session, model and cwd of
//! each tool call (`ToolContext`), and the two calls the host makes: `feedback_tool` and `command`.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod report;
mod store;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use serde_json::{Value, json};
use spidair_ext::effect::Effect;
use spidair_ext::event::{EventName, HostEvent};
use spidair_ext::registry::{Cx, Extension, ToolCall};

pub use report::FeedbackConfig;
use report::{
    COSTS, FORGEJO_LABEL, FORGEJO_LABEL_COLOR, FeedbackEntry, LIST_SIZE, RATE_LIMIT, comment_body, iso_utc, issue_body,
    issue_title, list_text, scrub,
};

/// `Date.now` in milliseconds since the epoch, for the wall clock.
fn system_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

const TOOL_DESCRIPTION: &str = "Report harness friction that cost you tokens or time (a misleading tool description, a guard that blocked with no hint, a retry loop). One call per problem; returns 'noted'.";
/// The `feedback` tool's one-line prompt snippet (`pi.registerTool`), which the system prompt lists.
pub const PROMPT_SNIPPET: &str = "Report harness friction that wasted your tokens or time";
const INVALID_ARGS: &str = "feedback needs target, note (strings) and cost (tokens, time or both)";
const NOT_SAVED: &str = "feedback not saved (the feedback file could not be written)";

/// What the handler context (`ctx`) gives one tool call: the session, the model id (`None` reads as `unknown`) and cwd.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolContext {
    /// The session file, or the session id when it has none (`sessionFile ?? getSessionId()`).
    pub session: String,
    /// The model id, when one is selected.
    pub model: Option<String>,
    /// The working directory.
    pub cwd: String,
}

/// The ported `feedback` extension. Register it with `Registry::register(Box::new(PortedExt::default()))`.
pub struct PortedExt {
    /// Whether `load()` has pushed the registrations.
    loaded: bool,
    /// `Date.now`, in milliseconds. Wall clock by default; tests and replays put their own (see `with_clock`).
    clock: Box<dyn Fn() -> i64 + Send>,
    /// The `feedback` config namespace, from the host (`with_config`). Defaults to `FEEDBACK_DEFAULTS`.
    config: FeedbackConfig,
    /// The feedback file (`feedbackFile()`, or the path the host gives with `with_file`).
    file: PathBuf,
    /// `count`: reports filed in this session. Reset by `session_start`.
    count: usize,
    /// `lastToolCallId`: the id of the last tool result. Empty ids are not kept.
    last_tool_call_id: Option<String>,
}

impl PortedExt {
    /// The initial closure state, from the source's initializers. Wall clock; the feedback file from the environment.
    pub fn new() -> Self {
        Self::with_clock(system_clock_ms)
    }

    /// Like `new`, with `clock` in place of `Date.now` (milliseconds since the epoch).
    pub fn with_clock(clock: impl Fn() -> i64 + Send + 'static) -> Self {
        Self {
            loaded: false,
            clock: Box::new(clock),
            config: FeedbackConfig::default(),
            file: store::feedback_path(),
            count: 0,
            last_tool_call_id: None,
        }
    }

    /// The `feedback` config namespace. HOST-READ: the host resolves it (the TypeScript `loadConfig` read two files).
    #[must_use]
    pub fn with_config(mut self, config: FeedbackConfig) -> Self {
        self.config = config;
        self
    }

    /// The feedback file path (`deps.file`).
    #[must_use]
    pub fn with_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.file = file.into();
        self
    }

    /// Pushes the factory-body effects (the tool and the command registration) once. `on_event` and `command` call this
    /// too, so the first dispatch carries them.
    pub fn load(&mut self, cx: &mut Cx<'_>) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        cx.effects.push(Effect::RegisterTool {
            name: "feedback".to_string(),
        });
        cx.effects.push(Effect::RegisterCommand {
            name: "feedback".to_string(),
        });
    }

    /// The `feedback` tool's definition for the host (`pi.registerTool`). Only the name reaches the host through
    /// `Effect::RegisterTool`; the host takes the rest from here.
    pub fn tool_definition() -> Value {
        json!({
            "name": "feedback",
            "label": "Feedback",
            "description": TOOL_DESCRIPTION,
            "promptSnippet": PROMPT_SNIPPET,
            "parameters": {
                "type": "object",
                "required": ["target", "cost", "note"],
                "properties": {
                    "target": { "type": "string", "description": "What caused it: a tool name, a guard, an instruction, or a file." },
                    "cost": { "type": "string", "enum": COSTS, "description": "What it cost you." },
                    "note": { "type": "string", "description": "One sentence: what happened and why it wasted effort." }
                }
            }
        })
    }

    /// The `feedback` tool's `execute`, which the host calls through `Extension::call_tool`. Arguments that fail the
    /// schema get an error result and nothing is recorded (the TypeScript's `TypeBox` check runs before `execute`).
    /// Past the session limit the answer is "noted (limit reached)" and nothing is recorded.
    pub fn feedback_tool(&mut self, params: &Value, ctx: &ToolContext, cx: &mut Cx<'_>) -> Value {
        let Some(args) = parse_args(params) else {
            return tool_text(INVALID_ARGS, true);
        };
        if self.count >= RATE_LIMIT {
            return tool_text("noted (limit reached)", false);
        }
        self.count += 1;
        let entry = FeedbackEntry {
            ts: iso_utc((self.clock)()),
            session: ctx.session.clone(),
            model: ctx.model.clone().unwrap_or_else(|| "unknown".to_string()),
            cwd: ctx.cwd.clone(),
            target: scrub(&args.target),
            cost: args.cost,
            note: scrub(&args.note),
            last_tool_call_id: self.last_tool_call_id.clone(),
        };
        // The TypeScript throws here, so nothing is filed to Forgejo either.
        if store::append_entry(&self.file, &entry).is_err() {
            return tool_text(NOT_SAVED, true);
        }
        if !self.config.forgejo_url.is_empty() {
            cx.effects.push(self.file_issue(&entry));
        }
        tool_text("noted", false)
    }

    /// The `FileIssue` effect for `entry`. The host lists the open issues with the label, comments on the one with the
    /// same title, or else creates the label if missing and files the issue. A failure is not reported back.
    fn file_issue(&self, entry: &FeedbackEntry) -> Effect {
        let url = &self.config.forgejo_url;
        Effect::FileIssue {
            base_url: url.strip_suffix('/').unwrap_or(url).to_string(),
            repo: self.config.forgejo_repo.clone(),
            token_file: self.config.forgejo_token_file.clone(),
            label: FORGEJO_LABEL.to_string(),
            label_color: FORGEJO_LABEL_COLOR.to_string(),
            title: issue_title(&entry.target),
            body: issue_body(entry),
            comment: comment_body(entry),
        }
    }

    /// The `feedback` command (`/feedback`): lists the last reports as a notice. Nothing is returned; no other name
    /// is handled.
    pub fn command(&mut self, name: &str, _args: &str, cx: &mut Cx<'_>) -> Option<Value> {
        self.load(cx);
        if name != "feedback" {
            return None;
        }
        let reports = store::read_entries(&self.file, LIST_SIZE);
        cx.effects.push(Effect::Notify {
            level: "info".to_string(),
            message: list_text(&reports),
        });
        None
    }
}

impl Default for PortedExt {
    fn default() -> Self {
        Self::new()
    }
}

impl Extension for PortedExt {
    fn name(&self) -> &'static str {
        "feedback"
    }

    fn handles(&self, name: EventName) -> bool {
        matches!(name, EventName::SessionStart | EventName::ToolResult)
    }

    /// The `feedback` tool as the model sees it (`pi.registerTool`): name, description, prompt snippet and schema.
    fn tools(&self) -> Vec<Value> {
        vec![Self::tool_definition()]
    }

    /// The `feedback` tool's `execute` (`feedback_tool`). The host runs it with the session's cwd; it does not hand an
    /// extension tool the session file or the model, so a report records `session: unknown` and `model: unknown`
    /// (`ToolContext::model == None`) rather than a value nothing read.
    fn call_tool(&mut self, name: &str, call: &ToolCall<'_>, cx: &mut Cx<'_>) -> Option<Value> {
        if name != "feedback" {
            return None;
        }
        self.load(cx);
        Some(self.feedback_tool(
            call.args,
            &ToolContext {
                session: "unknown".to_string(),
                model: None,
                cwd: call.cwd.to_string(),
            },
            cx,
        ))
    }

    fn on_event(&mut self, event: &HostEvent, cx: &mut Cx<'_>) -> Value {
        self.load(cx);
        match event.name {
            // `pi.on("session_start", () => { count = 0; })`
            EventName::SessionStart => self.count = 0,
            // `pi.on("tool_result", (event) => { lastToolCallId = event.toolCallId; })`
            EventName::ToolResult => {
                self.last_tool_call_id = event
                    .payload
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned);
            }
            _ => {}
        }
        Value::Null
    }
}

/// The three arguments of one call, already checked against the schema.
struct Args {
    target: String,
    cost: String,
    note: String,
}

/// The schema check: `target` and `note` are strings, `cost` is one of `COSTS`.
fn parse_args(params: &Value) -> Option<Args> {
    let text = |key: &str| params.get(key).and_then(Value::as_str).map(str::to_owned);
    let cost = text("cost")?;
    if !COSTS.contains(&cost.as_str()) {
        return None;
    }
    Some(Args {
        target: text("target")?,
        cost,
        note: text("note")?,
    })
}

/// A tool result with one text block.
fn tool_text(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "details": {}, "isError": is_error })
}
