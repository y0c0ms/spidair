//! Background jobs (LEAN-CORE.md "Background tool calls"): the registry, delivery of results as `custom`
//! messages, and the built-in `job` tool.
//!
//! The receipt of a job that went to the background names the job id and the `job` tool, and its result arrives as its
//! own message: nothing about a job goes into the system prompt, which is part of the cached prefix and must not move
//! when a job starts or ends (docs/CACHE-BUSTS.md C8).

use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::{Value, json};
use spidair_types::{
    AgentEvent, Arrival, BoxFuture, CancelToken, ContentBlock, CustomMessage, Extra, Job, JobProgress, Message,
    Preempt, Result, Tool, ToolCall, ToolContext, ToolDef, ToolOutcome, ToolOutput, UserContent, ids,
};
use tokio::sync::{mpsc, watch};

use crate::agent::{Agent, Inner, Owed, State, spawn};

/// `customType` of the message that delivers a job result.
pub const JOB_RESULT_TYPE: &str = "job_result";
/// Name of the built-in tool that waits for, checks or cancels jobs.
pub const JOB_TOOL_NAME: &str = "job";
/// How long `job wait` waits without a `timeout` argument.
const DEFAULT_WAIT_SECS: f64 = 60.0;

/// Where a job stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    /// Still running.
    Running,
    /// Finished with a result.
    Done,
    /// Finished with an error result.
    Failed,
    /// Cancelled (by the model, the user or shutdown).
    Cancelled,
}

impl JobStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A background job as the UI sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct JobInfo {
    /// Job id (`job-xxxxxxxx`).
    pub id: String,
    /// The call that started it.
    pub tool_call_id: String,
    /// The tool that started it.
    pub tool_name: String,
    /// The receipt (what runs).
    pub summary: String,
    /// Where it stands.
    pub status: JobStatus,
    /// Files that grow while it runs (see [`Job::logs`]).
    pub logs: Vec<PathBuf>,
}

pub(crate) struct JobEntry {
    pub(crate) info: JobInfo,
    /// The session that was in place when the job started: its result belongs there.
    session: Option<String>,
    pub(crate) cancel: CancelToken,
    result: watch::Sender<Option<ToolOutput>>,
    /// See [`Job::delegated`].
    pub(crate) delegated: bool,
    /// `true` once the job's tool has stopped: its result came, or it was cancelled and its tool ended (see [`register`]).
    /// `Agent::halt` waits for it, so a cancelled job's process is gone before the engine hands over.
    pub(crate) ended: watch::Receiver<bool>,
    /// `job wait` calls waiting now: they take the result, so it is not delivered again.
    waiters: usize,
    /// The model cancelled it through the `job` tool: no delivery.
    claimed: bool,
}

/// Registers `job` started by `call` and returns the receipt result of the call.
pub(crate) fn register(agent: &Agent, job: Job, call: &ToolCall) -> ToolOutput {
    let Job {
        id,
        receipt,
        result,
        cancel,
        logs,
        progress,
        delegated,
    } = job;
    let log = logs.first().cloned();
    let info = JobInfo {
        id: id.clone(),
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        summary: receipt.clone(),
        status: JobStatus::Running,
        logs,
    };
    let (ended_tx, ended_rx) = watch::channel(false);
    agent.with(|st| {
        st.emit(&AgentEvent::JobStarted {
            job_id: id.clone(),
            tool_call_id: call.id.clone(),
            summary: receipt.clone(),
            log,
        });
        st.jobs.push(JobEntry {
            info,
            session: st.cfg.session_id.clone(),
            cancel: cancel.clone(),
            result: watch::Sender::new(None),
            delegated,
            ended: ended_rx,
            waiters: 0,
            claimed: false,
        });
        // The agent stopped while the tool started its job: nobody would cancel it any more.
        if st.shut_down() {
            finish(
                agent,
                st,
                &id,
                ToolOutput::error("job cancelled: the engine has stopped"),
                true,
            );
        }
    });
    if let Some(lines) = progress {
        relay_progress(agent.clone(), id.clone(), lines);
    }
    let watcher = agent.clone();
    let job_id = id.clone();
    spawn(async move {
        let mut result = result;
        // The tool's answer, `Err` when it dropped its completer; `None` while it is still at work on a cancelled job.
        let answer = tokio::select! {
            biased;
            r = &mut result => Some(r),
            () = cancel.cancelled() => None,
        };
        let stopped = answer.is_some();
        let (out, cancelled) = match answer {
            Some(Ok(out)) => (out, false),
            _ if cancel.is_cancelled() => (ToolOutput::error("job cancelled"), true),
            _ => (ToolOutput::error("job ended without a result"), false),
        };
        let out = if cancelled {
            out
        } else {
            after_hook(&watcher, &job_id, out).await
        };
        finish(&watcher, &mut watcher.lock(), &job_id, out, cancelled);
        // A cancelled tool stops its process and then answers or drops its completer: the job has ended at that point.
        if !stopped {
            let _ = result.await;
        }
        ended_tx.send_replace(true);
    });
    ToolOutput::text(format!(
        "{receipt}\n[background job {id}: the result arrives as a message; use the `job` tool to wait, check or cancel]"
    ))
    .with_details(json!({"jobId": id}))
}

/// Reports what a job prints about itself as events, until its tool stops telling.
fn relay_progress(relay: Agent, job_id: String, mut lines: mpsc::UnboundedReceiver<JobProgress>) {
    spawn(async move {
        while let Some(report) = lines.recv().await {
            let event = match report {
                JobProgress::Pid(pid) => AgentEvent::JobPid {
                    job_id: job_id.clone(),
                    pid,
                },
                JobProgress::LastLine(last_line) => AgentEvent::JobProgress {
                    job_id: job_id.clone(),
                    last_line,
                },
            };
            relay.with(|st| st.emit(&event));
        }
    });
}

/// Waits up to `grace` for `job` to end, or until the run's `cancel` (its task is dropped soon after, and a job nobody
/// registered would run on unseen): its result, or the job (still running) to register. A job whose tool dropped
/// it without a result in that time ends as an error, and a cancelled one as cancelled, as [`register`] would say.
pub(crate) async fn await_grace(
    mut job: Job,
    grace: Duration,
    cancel: &CancelToken,
) -> std::result::Result<ToolOutput, Job> {
    if grace.is_zero() {
        return Err(job);
    }
    tokio::select! {
        biased;
        r = &mut job.result => Ok(r.unwrap_or_else(|_| {
            ToolOutput::error(if job.cancel.is_cancelled() { "job cancelled" } else { "job ended without a result" })
        })),
        () = cancel.cancelled() => Err(job),
        () = tokio::time::sleep(grace) => Err(job),
    }
}

/// Takes back the delivery of job `id` that is queued and not yet sent: the `job` tool is returning that result, and
/// the queued copy reached the model a second time after it (a job that ended before `job wait` was called).
fn drop_pending_delivery(st: &mut State, id: &str) {
    st.deliveries.retain(|m| job_result_id(m) != Some(id));
}

/// The job id of a `job_result` message, `None` for any other message.
pub(crate) fn job_result_id(message: &Message) -> Option<&str> {
    match message {
        Message::Custom(c) if c.custom_type == JOB_RESULT_TYPE => c.details.as_ref()?.get("jobId")?.as_str(),
        _ => None,
    }
}

/// Notes that a `job` call returns job `id`'s state. When the job has `ended`, its result has reached the model: the
/// queued delivery of it is dropped and the job's hook is told (see [`crate::config::JobDelivered`]).
fn returned_result(st: &mut State, id: &str, ended: bool) {
    drop_pending_delivery(st, id);
    if ended && let Some(hook) = st.cfg.job_delivered.clone() {
        hook(id);
    }
}

impl Agent {
    /// Delivers `result` (see [`recovered_result`]) to the conversation in place: the agent starts a run with it when idle, else
    /// it waits for the active run's next batch boundary, as the result of a job does.
    pub fn deliver(&self, result: Message) {
        self.with(|st| self.start_or_deliver(st, result));
    }

    /// Delivers `result` to `session`: now when it is the one in place, else when it is opened again (see
    /// [`Agent::deliver_owed`]), and the user is told that it waits. For work that outlasts the conversation it was asked in.
    pub fn deliver_to(&self, session: Option<String>, result: Message) {
        self.with(|st| {
            if session == st.cfg.session_id {
                return self.start_or_deliver(st, result);
            }
            st.owed.push(Owed {
                session,
                message: result,
                told: false,
            });
            tell_owed(st);
        });
    }
}

/// The message that delivers a result no job of this process brings: of a run an earlier engine process finished, or of one the
/// operator answered. `job_id` is the id it delivers under, `tool_name` the tool that ran it.
pub fn recovered_result(job_id: &str, tool_name: &str, out: &ToolOutput) -> Message {
    let info = JobInfo {
        id: job_id.to_owned(),
        tool_call_id: String::new(),
        tool_name: tool_name.to_owned(),
        summary: String::new(),
        status: if out.is_error {
            JobStatus::Failed
        } else {
            JobStatus::Done
        },
        logs: Vec::new(),
    };
    delivery(&info, out)
}

/// The result `out` of job `id` as the tool hook leaves it. The hook may run a command of the user's for many seconds: it runs
/// on a thread that may block, and never under the agent's lock, which Esc, a steer and every event need. A hook that panics
/// costs the result, not the job's end.
async fn after_hook(agent: &Agent, id: &str, out: ToolOutput) -> ToolOutput {
    let found = agent.with(|st| {
        let job = st
            .jobs
            .iter()
            .find(|j| j.info.id == id && j.info.status == JobStatus::Running)?;
        Some((
            st.cfg.tool_hook.clone()?,
            job.info.tool_call_id.clone(),
            job.info.tool_name.clone(),
        ))
    });
    let Some((hook, call, tool)) = found else { return out };
    tokio::task::spawn_blocking(move || hook.after_result(&call, &tool, out))
        .await
        .unwrap_or_else(|e| ToolOutput::error(format!("the job's result was lost in a hook: {e}")))
}

/// Records the end of job `id` (no-op when it already ended): `job_finished`, then delivery unless a waiter took
/// the result or the model cancelled it. `out` has been through the tool hook (see [`after_hook`]); the engine's own words for
/// a cancelled job need none.
pub(crate) fn finish(agent: &Agent, st: &mut State, id: &str, out: ToolOutput, cancelled: bool) {
    let Some(job) = st
        .jobs
        .iter_mut()
        .find(|j| j.info.id == id && j.info.status == JobStatus::Running)
    else {
        return;
    };
    job.cancel.cancel();
    job.info.status = if cancelled {
        JobStatus::Cancelled
    } else if out.is_error {
        JobStatus::Failed
    } else {
        JobStatus::Done
    };
    job.result.send_replace(Some(out.clone()));
    let message = (job.waiters == 0 && !job.claimed).then(|| delivery(&job.info, &out));
    let (session, call) = (job.session.clone(), job.info.tool_call_id.clone());
    st.emit(&AgentEvent::JobFinished {
        job_id: id.to_owned(),
        exit_code: exit_code(&out),
        cancelled,
        result: out,
    });
    let Some(message) = message else { return };
    // A fork or a clone goes on with the conversation that started the job: the result belongs there too.
    if session == st.cfg.session_id || holds_call(&st.messages, &call) {
        return agent.start_or_deliver(st, message);
    }
    st.owed.push(Owed {
        session,
        message,
        told: false,
    });
    tell_owed(st);
}

/// Tells the user of each result that waits for another session, once.
pub(crate) fn tell_owed(st: &mut State) {
    let notify = st.cfg.notify.clone();
    let saved = st.cfg.saved;
    for owed in st.owed.iter_mut().filter(|owed| !owed.told) {
        owed.told = true;
        let Message::Custom(result) = &owed.message else {
            continue;
        };
        let named = |key: &str| result.details.as_ref().and_then(|d| d.get(key)?.as_str());
        let (Some(notify), Some(id), Some(tool)) = (&notify, named("jobId"), named("toolName")) else {
            continue;
        };
        // What to do comes first: a notice is one line, and a narrow screen cuts it.
        notify(&if saved {
            format!("Another session's job ended: /resume it for the result ({tool}, {id})")
        } else {
            format!("A job of the unsaved session ended: no model gets it ({tool}, {id})")
        });
    }
}

/// Cancels every running job and records each as cancelled, with `why` as its result.
pub(crate) fn cancel_all(agent: &Agent, st: &mut State, why: &str) {
    let running: Vec<String> = st
        .jobs
        .iter()
        .filter(|j| j.info.status == JobStatus::Running)
        .map(|j| j.info.id.clone())
        .collect();
    for id in running {
        finish(agent, st, &id, ToolOutput::error(why), true);
    }
}

/// Whether the job result `message` belongs to the conversation `messages`: it holds the call that started the job.
pub(crate) fn belongs_to(message: &Message, messages: &[Message]) -> bool {
    let Message::Custom(result) = message else { return false };
    let call = result.details.as_ref().and_then(|d| d.get("toolCallId")?.as_str());
    call.is_some_and(|id| holds_call(messages, id))
}

/// Whether the conversation holds the tool call `id`.
/// Whether `job` still runs and its result would join (or start) a run of the conversation now open: it was started in
/// this session, or the conversation holds its call.
pub(crate) fn reports_here(st: &State, job: &JobEntry) -> bool {
    job.info.status == JobStatus::Running
        && (job.session == st.cfg.session_id || holds_call(&st.messages, &job.info.tool_call_id))
}

pub(crate) fn holds_call(messages: &[Message], id: &str) -> bool {
    messages
        .iter()
        .any(|m| matches!(m, Message::Assistant(a) if a.tool_calls().any(|call| call.id == id)))
}

/// The exit code a tool reports for its process in the result's `details` (`exitCode`), if it has one.
fn exit_code(out: &ToolOutput) -> Option<i32> {
    let code = out.details.as_ref()?.get("exitCode")?.as_i64()?;
    i32::try_from(code).ok()
}

/// The `custom` message that hands a job result to the model: the job id, the tool that ran it and how it ended, then
/// the result on its own line. The raw tool-call id stays in `details` (the UI's link to the call) and out of the text
/// the model reads: it named nothing the model could use.
fn delivery(info: &JobInfo, out: &ToolOutput) -> Message {
    let mut content = vec![ContentBlock::text(format!(
        "Background job {} ({}) {}:\n",
        info.id,
        info.tool_name,
        info.status.as_str()
    ))];
    content.extend(out.content.iter().cloned());
    Message::Custom(CustomMessage {
        custom_type: JOB_RESULT_TYPE.to_owned(),
        content: UserContent::Blocks(content),
        display: true,
        details: Some(json!({
            "jobId": info.id,
            "toolCallId": info.tool_call_id,
            "toolName": info.tool_name,
            "isError": out.is_error,
        })),
        timestamp: ids::now_ms(),
        extra: Extra::new(),
    })
}

/// The `job` tool bound to `agent`'s job registry: waits for, checks or cancels a background job.
///
/// The engine builds it once per run and hands it to the dormant-tool registry, so `job` is declared only after a
/// prompt or `enable_tools` loads it.
pub fn job_tool(agent: &Agent) -> Arc<dyn Tool> {
    Arc::new(JobTool(agent.downgrade()))
}

/// The built-in `job` tool.
pub(crate) struct JobTool(pub(crate) Weak<Inner>);

impl Tool for JobTool {
    fn definition(&self) -> ToolDef {
        ToolDef {
            name: JOB_TOOL_NAME.to_owned(),
            description: "Wait for, check or cancel a background job started by another tool call.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["wait", "status", "cancel"]},
                    "id": {"type": "string", "description": "Job id (job-...)"},
                    "timeout": {"type": "number", "description": "wait: seconds to wait (default 60)"},
                },
                "required": ["action", "id"],
            }),
            ..Default::default()
        }
    }

    fn execute(&self, _call_id: String, args: Value, ctx: ToolContext) -> BoxFuture<'_, Result<ToolOutcome>> {
        Box::pin(async move {
            let Some(agent) = Agent::from_weak(&self.0) else {
                return Ok(ToolOutcome::Done(ToolOutput::error("agent is gone")));
            };
            let id = args.get("id").and_then(Value::as_str).unwrap_or_default();
            let out = match args.get("action").and_then(Value::as_str) {
                Some("status") => status(&agent, id),
                Some("cancel") => cancel(&agent, id),
                Some("wait") => {
                    let secs = args.get("timeout").and_then(Value::as_f64).unwrap_or(DEFAULT_WAIT_SECS);
                    let mut preempt = ctx.updates.preempt();
                    let mut arrival = ctx.updates.input_arrives();
                    wait(
                        &agent,
                        id,
                        Duration::from_secs_f64(secs.clamp(0.0, 3600.0)),
                        &ctx.cancel,
                        &mut preempt,
                        &mut arrival,
                    )
                    .await
                }
                _ => ToolOutput::error("action must be wait, status or cancel"),
            };
            Ok(ToolOutcome::Done(out))
        })
    }
}

fn unknown(id: &str) -> ToolOutput {
    ToolOutput::error(format!("no job {id:?}"))
}

/// `Job x <status>` followed by the result when there is one.
fn report(id: &str, status: JobStatus, result: Option<&ToolOutput>) -> ToolOutput {
    let mut content = vec![ContentBlock::text(format!("Job {id} {}", status.as_str()))];
    if let Some(r) = result {
        content.extend(r.content.iter().cloned());
    }
    ToolOutput {
        content,
        details: Some(json!({"jobId": id, "status": status.as_str()})),
        is_error: result.is_some_and(|r| r.is_error),
    }
}

fn status(agent: &Agent, id: &str) -> ToolOutput {
    let mut st = agent.lock();
    let (out, ended) = match st.jobs.iter().find(|j| j.info.id == id) {
        Some(j) => (
            report(id, j.info.status, j.result.borrow().as_ref()),
            j.info.status != JobStatus::Running,
        ),
        None => return unknown(id),
    };
    returned_result(&mut st, id, ended);
    out
}

fn cancel(agent: &Agent, id: &str) -> ToolOutput {
    let mut st = agent.lock();
    let Some(job) = st.jobs.iter_mut().find(|j| j.info.id == id) else {
        return unknown(id);
    };
    if job.info.status != JobStatus::Running {
        let out = report(id, job.info.status, job.result.borrow().as_ref());
        returned_result(&mut st, id, true);
        return out;
    }
    job.claimed = true;
    finish(agent, &mut st, id, ToolOutput::error("job cancelled"), true);
    returned_result(&mut st, id, true);
    report(id, JobStatus::Cancelled, None)
}

/// Waits for job `id` up to `timeout`, until `cancel` (Esc), or until an operator message is queued (`preempt`, or a
/// message that arrives during the wait): then the wait returns "interrupted by the operator" with the job still running,
/// and its result arrives as a message when it ends, as for a job nobody waited on.
async fn wait(
    agent: &Agent,
    id: &str,
    timeout: Duration,
    cancel: &CancelToken,
    preempt: &mut Preempt,
    arrival: &mut Arrival,
) -> ToolOutput {
    let mut rx = {
        let mut st = agent.lock();
        let Some(job) = st.jobs.iter_mut().find(|j| j.info.id == id) else {
            return unknown(id);
        };
        if job.info.status != JobStatus::Running {
            let out = report(id, job.info.status, job.result.borrow().as_ref());
            returned_result(&mut st, id, true);
            return out;
        }
        job.waiters += 1;
        job.result.subscribe()
    };
    let mut interrupted = false;
    tokio::select! {
        biased;
        _ = rx.wait_for(Option::is_some) => {}
        () = preempt.requested() => interrupted = true,
        () = arrival.requested() => interrupted = true,
        () = tokio::time::sleep(timeout) => {}
        () = cancel.cancelled() => interrupted = true,
    }
    // Read the outcome under the lock: a result that arrived during a timeout is not lost.
    let mut st = agent.lock();
    let Some(job) = st.jobs.iter_mut().find(|j| j.info.id == id) else {
        return unknown(id);
    };
    job.waiters -= 1;
    let running = job.info.status == JobStatus::Running;
    let out = if interrupted && running {
        ToolOutput::text(format!(
            "Wait interrupted by the operator. Job {id} is still running; its result arrives as a message when it ends."
        ))
        .with_details(json!({"jobId": id, "status": JobStatus::Running.as_str()}))
    } else {
        report(id, job.info.status, job.result.borrow().as_ref())
    };
    returned_result(&mut st, id, !running);
    out
}
