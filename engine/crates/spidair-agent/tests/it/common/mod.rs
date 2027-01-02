//! Scripted mock provider and mock tools for the agent tests.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers fail the test on misuse"
)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_agent::{Agent, AgentConfig, AgentEvents};
use spidair_types::{
    AgentEvent, AssistantAccumulator, AssistantEvent, BoxFuture, CancelToken, Error, Job, Message, Model, Provider,
    Refusal, RequestWait, Result, StopReason, StreamRequest, Tool, ToolCall, ToolContext, ToolDef, ToolOutcome,
    ToolOutput,
};
use tokio::sync::{Notify, mpsc};

/// One scripted response.
pub(crate) enum Reply {
    /// Streams a text answer.
    Text(String),
    /// Asks for tool calls (`stopReason: toolUse`).
    Calls(Vec<ToolCall>),
    /// Tool calls cut off by the token limit (`stopReason: length`).
    Length(Vec<ToolCall>),
    /// Streams "partial" and then waits for cancellation.
    Hang,
    /// Fails with an error event.
    Fail(String),
    /// Fails with an error event that names where the provider refused the request.
    Refuse(String, Refusal),
    /// Closes the stream without `done`.
    Truncated,
    /// Tells these waits, then plays the reply.
    Waits(Vec<RequestWait>, Box<Reply>),
    /// Waits for the notify, then plays the reply.
    Gate(Arc<Notify>, Box<Reply>),
}

pub(crate) fn text(t: &str) -> Reply {
    Reply::Text(t.to_owned())
}

pub(crate) fn call(id: &str, name: &str, args: Value) -> ToolCall {
    ToolCall::new(id, name, args)
}

pub(crate) fn calls(list: Vec<ToolCall>) -> Reply {
    Reply::Calls(list)
}

type Script = Box<dyn FnOnce(&StreamRequest) -> Reply + Send>;

/// A provider that plays scripted replies in order ("done" when the script is empty) and records requests.
#[derive(Default)]
pub(crate) struct Mock {
    script: Mutex<VecDeque<Script>>,
    pub(crate) requests: Mutex<Vec<StreamRequest>>,
}

impl Mock {
    pub(crate) fn new(replies: Vec<Reply>) -> Arc<Self> {
        let mock = Arc::new(Self::default());
        for r in replies {
            mock.push(r);
        }
        mock
    }

    pub(crate) fn push(&self, reply: Reply) {
        self.push_fn(move |_| reply);
    }

    /// Adds a reply computed from the request it answers.
    pub(crate) fn push_fn(&self, f: impl FnOnce(&StreamRequest) -> Reply + Send + 'static) {
        self.script.lock().unwrap().push_back(Box::new(f));
    }

    pub(crate) fn request(&self, i: usize) -> StreamRequest {
        self.requests.lock().unwrap()[i].clone()
    }

    pub(crate) fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Provider for Mock {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let next = self.script.lock().unwrap().pop_front();
        let reply = next.map_or_else(|| text("done"), |f| f(&req));
        let model = req.model.clone();
        self.requests.lock().unwrap().push(req);
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(play(reply, model, cancel, tx));
        rx
    }
}

fn play(reply: Reply, model: Model, cancel: CancelToken, tx: mpsc::Sender<AssistantEvent>) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        let mut acc = AssistantAccumulator::new(&model);
        if let Reply::Refuse(_, refusal) = &reply {
            acc.message_mut().set_refusal(refusal);
        }
        let mut events = vec![AssistantEvent::Start];
        let (reason, error) = match reply {
            Reply::Gate(gate, inner) => {
                gate.notified().await;
                return play(*inner, model, cancel, tx).await;
            }
            Reply::Waits(waits, inner) => {
                for wait in waits {
                    let _ = tx.send(AssistantEvent::Waiting { wait }).await;
                }
                return play(*inner, model, cancel, tx).await;
            }
            Reply::Text(t) => {
                events.push(AssistantEvent::TextStart { content_index: 0 });
                events.push(AssistantEvent::TextDelta {
                    content_index: 0,
                    delta: t,
                });
                events.push(AssistantEvent::TextEnd {
                    content_index: 0,
                    text_signature: None,
                });
                (StopReason::Stop, None)
            }
            Reply::Calls(list) | Reply::Length(list) if list.is_empty() => (StopReason::Stop, None),
            Reply::Calls(list) => {
                tool_events(&mut events, list);
                (StopReason::ToolUse, None)
            }
            Reply::Length(list) => {
                tool_events(&mut events, list);
                (StopReason::Length, None)
            }
            Reply::Hang => {
                events.push(AssistantEvent::TextStart { content_index: 0 });
                events.push(AssistantEvent::TextDelta {
                    content_index: 0,
                    delta: "partial".into(),
                });
                (StopReason::Aborted, Some("aborted".to_owned()))
            }
            Reply::Fail(m) | Reply::Refuse(m, _) => (StopReason::Error, Some(m)),
            Reply::Truncated => {
                let _ = tx.send(AssistantEvent::Start).await;
                return;
            }
        };
        for ev in events {
            acc.apply(&ev);
            let _ = tx.send(ev).await;
        }
        if reason == StopReason::Aborted {
            cancel.cancelled().await;
        }
        let mut message = acc.into_message();
        message.stop_reason = reason;
        message.error_message.clone_from(&error);
        let last = match error {
            None => AssistantEvent::Done {
                reason,
                message: Box::new(message),
            },
            Some(_) => AssistantEvent::Error {
                reason,
                message: Box::new(message),
                retryable: false,
            },
        };
        let _ = tx.send(last).await;
    })
}

fn tool_events(events: &mut Vec<AssistantEvent>, list: Vec<ToolCall>) {
    for (i, c) in list.into_iter().enumerate() {
        events.push(AssistantEvent::ToolCallStart {
            content_index: i,
            id: c.id.clone(),
            name: c.name.clone(),
        });
        events.push(AssistantEvent::ToolCallEnd {
            content_index: i,
            tool_call: c,
        });
    }
}

fn def(name: &str) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: format!("mock {name}"),
        parameters: json!({"type": "object"}),
        ..Default::default()
    }
}

fn ms(args: &Value) -> Duration {
    Duration::from_millis(args.get("ms").and_then(Value::as_u64).unwrap_or(0))
}

/// `echo`: returns its arguments at once, after one partial update.
pub(crate) struct Echo;

impl Tool for Echo {
    fn definition(&self) -> ToolDef {
        def("echo")
    }

    fn execute(&self, _id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        ctx.updates.send(ToolOutput::text("echoing"));
        Box::pin(async move { Ok(ToolOutcome::Done(ToolOutput::text(args.to_string()))) })
    }
}

/// `slow`: sleeps `ms` (after the `queued` ones before it), or returns `Err(Aborted)` when cancelled.
pub(crate) struct Slow;

impl Tool for Slow {
    fn definition(&self) -> ToolDef {
        def("slow")
    }

    fn queue(&self, args: &Value) -> Option<&'static str> {
        args.get("queued").map(|_| "slow")
    }

    fn execute(&self, _id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            tokio::select! {
                () = tokio::time::sleep(ms(&args)) => Ok(ToolOutcome::Done(ToolOutput::text("slept"))),
                () = ctx.cancel.cancelled() => Err(Error::Aborted),
            }
        })
    }
}

/// `fail`: an engine error.
pub(crate) struct Failing;

impl Tool for Failing {
    fn definition(&self) -> ToolDef {
        def("fail")
    }

    fn execute(&self, _id: String, _args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async { Err(Error::Tool("boom".into())) })
    }
}

/// `bg`: a background job that finishes with "bg done" after `ms` (or stops when cancelled).
pub(crate) struct Bg;

impl Tool for Bg {
    fn definition(&self) -> ToolDef {
        def("bg")
    }

    fn execute(&self, _id: String, args: Value, _ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let (job, done) = Job::new(format!("sleeping {}ms", ms(&args).as_millis()));
            tokio::spawn(async move {
                tokio::select! {
                    () = tokio::time::sleep(ms(&args)) => { done.complete(ToolOutput::text("bg done")); }
                    () = done.cancel.cancelled() => {}
                }
            });
            Ok(ToolOutcome::Pending(job))
        })
    }
}

pub(crate) fn model() -> Model {
    Model {
        id: "mock-1".into(),
        api: "mock".into(),
        provider: "mock".into(),
        max_tokens: 1000,
        ..Model::default()
    }
}

pub(crate) fn agent(mock: &Arc<Mock>) -> Agent {
    let mut cfg = AgentConfig::new(mock.clone(), model());
    cfg.system_prompt = "You are a test.".into();
    cfg.tools = vec![Arc::new(Echo), Arc::new(Slow), Arc::new(Failing), Arc::new(Bg)];
    Agent::new(cfg)
}

/// The `type` of an event.
pub(crate) fn kind(ev: &AgentEvent) -> String {
    serde_json::to_value(ev).unwrap()["type"].as_str().unwrap().to_owned()
}

/// Every event received so far.
pub(crate) fn drain(rx: &mut AgentEvents) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        out.push(ev);
    }
    out
}

/// The error the run ended with, as `events` report it (the last response of the last `AgentEnd`).
pub(crate) fn run_error(events: &[AgentEvent]) -> Option<String> {
    events.iter().rev().find_map(|event| match event {
        AgentEvent::AgentEnd { messages } => match messages.last() {
            Some(Message::Assistant(a)) => a.error_message.clone(),
            _ => None,
        },
        _ => None,
    })
}

/// Waits (5 s at most) for an event matching `pred`.
pub(crate) async fn until(rx: &mut AgentEvents, mut pred: impl FnMut(&AgentEvent) -> bool) -> AgentEvent {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ev = rx.recv().await.expect("agent dropped");
            if pred(&ev) {
                return ev;
            }
        }
    })
    .await
    .expect("event did not arrive")
}

/// Roles of `messages`.
pub(crate) fn roles(messages: &[Message]) -> Vec<String> {
    messages.iter().map(|m| m.role().to_owned()).collect()
}

/// The last assistant message.
pub(crate) fn last_assistant(agent: &Agent) -> spidair_types::AssistantMessage {
    agent
        .messages()
        .into_iter()
        .rev()
        .find_map(|m| match m {
            Message::Assistant(a) => Some(a),
            _ => None,
        })
        .expect("no assistant message")
}

/// The tool result for `call_id`.
pub(crate) fn result_of(agent: &Agent, call_id: &str) -> spidair_types::ToolResultMessage {
    agent
        .messages()
        .into_iter()
        .find_map(|m| match m {
            Message::ToolResult(r) if r.tool_call_id == call_id => Some(r),
            _ => None,
        })
        .expect("no tool result")
}

/// Text of a tool result.
pub(crate) fn result_text(r: &spidair_types::ToolResultMessage) -> String {
    spidair_types::blocks_text(&r.content)
}
