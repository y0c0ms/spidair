//! One run of the agent loop (Pi's `runLoop`): turns, streaming, tool batches.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use spidair_provider::is_context_overflow;
use spidair_types::{
    AgentEvent, AssistantAccumulator, AssistantEvent, AssistantMessage, CancelToken, CustomMessage, Error, Extra,
    Message, RequestWait, StopReason, StreamRequest, ThinkingLevel, Tool, ToolCall, ToolContext, ToolOutcome,
    ToolOutput, ToolResultMessage, ToolUpdates, Usage, UserContent, convert_to_llm, ids, log_line, without_nulls,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::agent::{Agent, spawn};
use crate::effort;
use crate::heal;
use crate::hook::ToolHook;
use crate::jobs::{self, JobTool, job_result_id};
use crate::lazy;
use crate::usage_wait;

/// Runs turns until the model stops and nothing is queued, the run is aborted, or a request fails. Then the usage
/// wait looks at the end: a run that ended on a usage limit schedules its resume.
pub(crate) async fn run(agent: Agent, initial: Vec<Message>, cancel: CancelToken) {
    let limit = run_turns(agent.clone(), initial, cancel).await;
    usage_wait::after_run(&agent, limit);
}

/// Starts a turn: its `pending` messages join the conversation (and `added`), then the job hook hears of each job result
/// among them, outside the lock.
fn enter_turn(agent: &Agent, pending: &mut Vec<Message>, added: &mut Vec<Message>) {
    let (delivered, job_delivered) = agent.with(|st| {
        st.emit(&AgentEvent::TurnStart);
        let mut delivered = Vec::new();
        for message in pending.drain(..) {
            delivered.extend(job_result_id(&message).map(str::to_owned));
            st.add_message(message.clone());
            added.push(message);
        }
        (delivered, st.cfg.job_delivered.clone())
    });
    if let Some(hook) = job_delivered {
        for id in &delivered {
            hook(id);
        }
    }
}

/// The turn loop of [`run`]. Returns the usage limit the run ended on, if it did (see `usage_wait`).
async fn run_turns(agent: Agent, initial: Vec<Message>, cancel: CancelToken) -> Option<usage_wait::Limit> {
    agent.with(|st| st.emit(&AgentEvent::AgentStart));
    let mut added: Vec<Message> = Vec::new();
    let mut pending = initial;
    let mut turn = 0;
    let mut healing = heal::Healing::default();
    loop {
        turn += 1;
        enter_turn(&agent, &mut pending, &mut added);
        // The hook hears of the turn here, in order with its calls; the TurnStart event above reaches subscribers
        // asynchronously and is not a reliable boundary for a hook's per-turn state.
        if let Some(hook) = agent.with(|st| st.cfg.tool_hook.clone()) {
            hook.turn_start();
        }
        first_request_barrier(&agent, turn).await;
        let message = stream_response(&agent, &cancel, turn).await;
        added.push(Message::Assistant(message.clone()));
        let message = match recover(&agent, message, &mut healing, &cancel).await {
            Recovery::Retry(notice) => {
                pending = vec![notice];
                continue;
            }
            Recovery::Stop(message) => keep_error(&mut added, message),
        };
        response_judged(&agent, &message, &mut healing);
        if matches!(message.stop_reason, StopReason::Error | StopReason::Aborted) {
            return end_failed_turn(&agent, message, &added, &cancel).await;
        }
        let calls: Vec<ToolCall> = message.tool_calls().cloned().collect();
        response_ended(&agent, turn, &message.usage, calls.is_empty());
        let results = if calls.is_empty() {
            Vec::new()
        } else {
            execute_batch(&agent, &calls, &cancel, message.stop_reason == StopReason::Length).await
        };
        agent.with(|st| {
            for result in &results {
                st.add_message(result.clone().into());
                added.push(result.clone().into());
            }
            st.emit(&AgentEvent::TurnEnd {
                message: Box::new(Message::Assistant(message)),
                tool_results: results,
            });
        });
        // The restart tool asks the run to end here: this turn's results are recorded (above) and the engine hands the
        // session over, so no model request is started for the hand-over to cut off.
        if agent.take_stop_after_turn() {
            agent.settle_events(&cancel).await;
            agent.with(|st| agent.end_run(st, &added));
            return None;
        }
        pending = next_turn_messages(&agent, &added, &cancel, calls.is_empty()).await?;
    }
}

/// What the end of a response settles: an overflow may be retried again after an answer, and the repairs of the conversation
/// are confirmed by an answer or taken back.
fn response_judged(agent: &Agent, message: &AssistantMessage, healing: &mut heal::Healing) {
    if message.stop_reason != StopReason::Error {
        agent.with(|st| st.overflow_retried = false);
    }
    let answered = !matches!(message.stop_reason, StopReason::Error | StopReason::Aborted);
    heal::settle(agent, healing, answered);
}

/// The response a run stops at, as the run reports it: the messages it added keep the same response, with its error.
fn keep_error(added: &mut [Message], message: AssistantMessage) -> AssistantMessage {
    if let Some(Message::Assistant(last)) = added.last_mut() {
        *last = message.clone();
    }
    message
}

/// What a failed response leads to: a retry after this notice, or the response as it stands.
enum Recovery {
    Retry(Message),
    Stop(AssistantMessage),
}

/// The recovery of a failed response: the compact-and-retry of an overflow ([`overflow_retry`]), else the repair of a refused
/// request ([`heal::after_refusal`]).
async fn recover(
    agent: &Agent,
    message: AssistantMessage,
    healing: &mut heal::Healing,
    cancel: &CancelToken,
) -> Recovery {
    // The compaction works on what the session holds, so repairs no answer has confirmed are taken back first.
    let window = agent.with(|st| st.cfg.model.context_window);
    if message.stop_reason == StopReason::Error && is_context_overflow(&message, window) {
        heal::settle(agent, healing, false);
    }
    if message.stop_reason == StopReason::Error
        && let Some(notice) = overflow_retry(agent, &message, cancel).await
    {
        return Recovery::Retry(notice);
    }
    match heal::after_refusal(agent, message, healing, cancel) {
        heal::Next::Retry(notice) => Recovery::Retry(notice),
        heal::Next::Stop(message) => Recovery::Stop(message),
    }
}

/// The custom type of the notice that the retried request carries (see [`overflow_retry`]).
const OVERFLOW_NOTICE_TYPE: &str = "overflow_retry";

/// The compact-and-retry after a request that overflowed the context window (Pi's overflow recovery): the conversation is
/// compacted and the request is sent once more. Returns the notice that joins the retried conversation. `None` when the
/// error is no overflow, when an overflow already retried has come again with no answer since, or when nothing was
/// compacted (the run then ends with `message`'s error).
async fn overflow_retry(agent: &Agent, message: &AssistantMessage, cancel: &CancelToken) -> Option<Message> {
    let window = agent.with(|st| st.cfg.model.context_window);
    if !is_context_overflow(message, window) {
        return None;
    }
    if agent.with(|st| st.overflow_retried) {
        return None;
    }
    let replaced = agent.overflow_compact(cancel).await?;
    agent.with(|st| st.overflow_retried = true);
    Some(Message::Custom(CustomMessage {
        custom_type: OVERFLOW_NOTICE_TYPE.to_owned(),
        content: UserContent::Text(format!("context full: compacted {replaced} entries and retried")),
        display: true,
        details: None,
        timestamp: ids::now_ms(),
        extra: Extra::new(),
    }))
}

/// The messages that start the next turn once a response's tool batch is done: `last` is the response without tool calls,
/// which ends the run unless something is queued (`None`). The turn's `turn_end` handlers may steer, so the steers are
/// queued before the decision (see [`Agent::settle_events`]).
async fn next_turn_messages(
    agent: &Agent,
    added: &[Message],
    cancel: &CancelToken,
    last: bool,
) -> Option<Vec<Message>> {
    agent.settle_events(cancel).await;
    if last {
        agent.auto_compact(cancel).await;
        return agent.next_or_finish(added, cancel);
    }
    if agent.checks_each_response() {
        agent.auto_compact(cancel).await;
    }
    Some(steering_for_next_turn(agent, cancel))
}

/// Ends the run after a response that errored or was aborted: its `turn_end` event, then the settle, then `agent_end`.
/// An error end starts the next run at once with the messages queued meanwhile (the error stays in the conversation);
/// an aborted run leaves them queued for the host's abort (`Agent::abort_and_send_queued`). Returns the usage limit
/// the response hit, if any (see `usage_wait`); `None` when queued messages took over the next run.
async fn end_failed_turn(
    agent: &Agent,
    message: AssistantMessage,
    added: &[Message],
    cancel: &CancelToken,
) -> Option<usage_wait::Limit> {
    let error = message.stop_reason == StopReason::Error;
    let limit = agent.with(|st| usage_wait::limit_of(st, &message));
    agent.with(|st| {
        st.emit(&AgentEvent::TurnEnd {
            message: Box::new(Message::Assistant(message)),
            tool_results: Vec::new(),
        });
    });
    agent.settle_events(cancel).await;
    let resume_queued = error && !cancel.is_cancelled();
    agent.with(|st| {
        agent.end_run(st, added);
        let resumed = resume_queued && agent.start_queued_in(st);
        // Noted in the step that ends the run: a prompt right after it is an input the resume must not come after.
        limit
            .filter(|_| !resumed)
            .map(|text| usage_wait::Limit::ended_run(st, text))
    })
}

/// The steering messages that join the next turn after a tool batch. An aborted run takes none: its next turn would be
/// aborted before it starts, and the queued message would be shown as that aborted turn's. They stay queued for the
/// next run.
pub(crate) fn steering_for_next_turn(agent: &Agent, cancel: &CancelToken) -> Vec<Message> {
    // Asked under the lock `Agent::abort` cancels under: an Esc in between would leave the steer in the aborted run.
    let taken = agent.with(|st| {
        if cancel.is_cancelled() {
            Vec::new()
        } else {
            st.take_steering()
        }
    });
    let steers = taken.iter().filter(|m| matches!(m, Message::User(_))).count();
    if steers > 0 {
        log_line(&format!("queue: {steers} steer(s) taken at a tool boundary"));
    }
    taken
}

/// Ends the response in `acc` with `reason` and `error`.
fn fail(acc: &mut AssistantAccumulator, reason: StopReason, error: String) {
    let message = acc.message_mut();
    message.stop_reason = reason;
    message.error_message = Some(error);
}

/// Waits for the agent's request barrier before a run's first request: the run's prompt is emitted by then, so a host
/// that persists events writes it before the request goes out (see [`Agent::set_request_barrier`]).
async fn first_request_barrier(agent: &Agent, turn: u32) {
    if turn != 1 {
        return;
    }
    if let Some(barrier) = agent.with(|st| st.request_barrier.clone()) {
        barrier().await;
    }
}

/// Tells the lifecycle hooks that the response of turn `turn` is final: `after_response` for every response, then
/// `turn_end` when it has no tool calls (`last`).
fn response_ended(agent: &Agent, turn: u32, usage: &Usage, last: bool) {
    let hooks = agent.with(|st| st.cfg.lifecycle_hooks.clone());
    for hook in &hooks {
        hook.after_response(turn, usage);
    }
    if last {
        for hook in &hooks {
            hook.turn_end(turn, usage);
        }
    }
}

/// The request effort of the next request. A model that takes mid-conversation effort sends the chosen level with each
/// request (its directive markers carry the level, see `spidair_provider`), so a change reaches the next request. Any other
/// model fixes it: the first request after the session starts or a compaction takes the chosen level, as the lifecycle
/// hooks map it (the effort ladder), and later requests send the same level.
///
/// The level is chosen and fixed as one step: a level set while the hooks map the one before is taken instead of it, so a
/// change that was accepted (see [`Agent::change_thinking`]) is in the request, or is told that it came too late.
///
/// Thinking is not turned on or off between the calls of a tool loop: the API refuses a request with thinking whose last
/// answer has a tool call and no thinking. Such a change waits for the first request after the loop.
fn request_effort(agent: &Agent) -> ThinkingLevel {
    let level = fixed_effort(agent);
    agent.with(|st| effort::loop_effort(&st.cfg.model, &st.messages, level).unwrap_or(level))
}

/// [`request_effort`] without the tool loop in hand.
fn fixed_effort(agent: &Agent) -> ThinkingLevel {
    loop {
        let (fixed, chosen, hooks, mid_convo) = agent.with(|st| {
            (
                st.request_thinking,
                st.cfg.thinking,
                st.cfg.lifecycle_hooks.clone(),
                spidair_provider::takes_mid_convo_effort(&st.cfg.model),
            )
        });
        if let Some(level) = fixed.filter(|_| !mid_convo) {
            return level;
        }
        // Only the request effort takes the mapped level: the chosen level stays the user's (`cfg.thinking`).
        let level = hooks.iter().fold(chosen, |level, hook| hook.request_thinking(level));
        let settled = agent.with(|st| {
            let settled = st.cfg.thinking == chosen;
            if settled {
                // On a model that takes mid-conversation effort too: the first request fixes thinking on or off, and a
                // change to or from off is refused from then on (`refusal`).
                st.request_thinking.get_or_insert(level);
            }
            settled
        });
        if settled {
            return level;
        }
    }
}

/// Streams one response; emits `message_start` / `message_update` / `message_end` and appends the final message.
/// `turn` is the 1-based number of the turn within the run.
async fn stream_response(agent: &Agent, cancel: &CancelToken, turn: u32) -> AssistantMessage {
    let started = Instant::now();
    // Not while a level is being saved: kept until this request's level is read.
    let free = agent.requests_free(cancel).await;
    let thinking = request_effort(agent);
    drop(free);
    let (mut req, messages, provider, hook, usage_from) = agent.with(|st| {
        let cfg = &st.cfg;
        let tools = agent.declared_tools(cfg);
        let req = StreamRequest {
            system_prompt: cfg.system_prompt.clone(),
            tools,
            thinking,
            max_tokens: cfg.max_tokens,
            overflow_recovery: !st.overflow_retried
                && cfg
                    .compaction
                    .as_ref()
                    .is_some_and(|c| c.recovers_overflow() && c.overflow_retry(&cfg.model)),
            session_id: cfg.session_id.clone(),
            tool_loads: cfg.tool_loads.clone(),
            longest_wait: cfg.longest_wait,
            ..StreamRequest::new(cfg.model.clone())
        };
        let mut messages = st.messages.clone();
        if spidair_provider::takes_mid_convo_effort(&cfg.model) {
            effort::fill_levels(&mut messages);
        }
        (
            req,
            messages,
            cfg.provider.clone(),
            cfg.context_hook.clone(),
            st.usage_from,
        )
    });
    // The message records the level of its request: the request effort, which the session keeps.
    let configured = req.thinking;
    let hooks = agent.with(|st| st.cfg.lifecycle_hooks.clone());
    let mut acc = AssistantAccumulator::new(&req.model);
    acc.message_mut().thinking_level = Some(configured.as_str().to_owned());
    acc.message_mut().request_settings = spidair_provider::request_settings(&req.model, &req.system_prompt, &req.tools);
    let mut start_sent = false;
    let mut waited = Duration::ZERO;
    if let Err(reason) = hooks.iter().try_for_each(|hook| hook.before_turn(turn)) {
        fail(&mut acc, StopReason::Error, reason);
    } else {
        let messages = match hook {
            Some(hook) => tokio::select! {
                biased;
                () = cancel.cancelled() => Err(Error::Aborted),
                r = hook.transform(messages, cancel.clone()) => r,
            },
            None => Ok(messages),
        };
        match messages {
            _ if cancel.is_cancelled() => fail(&mut acc, StopReason::Aborted, Error::Aborted.to_string()),
            Err(e) => fail(&mut acc, StopReason::Error, e.to_string()),
            Ok(messages) => {
                req.anchor_from = convert_to_llm(&messages[..usage_from.min(messages.len())]).len();
                req.messages = convert_to_llm(&messages);
                waited = stream_into(agent, &provider, req, cancel, &mut acc, &mut start_sent).await;
            }
        }
    }
    let mut message = acc.into_message();
    // The response's own time: hours spent waiting for a usage window are not the model's.
    message.duration_ms = u64::try_from(started.elapsed().saturating_sub(waited).as_millis()).ok();
    agent.with(|st| {
        if !start_sent {
            st.emit(&AgentEvent::MessageStart {
                message: Box::new(Message::Assistant(message.clone())),
            });
        }
        st.emit(&AgentEvent::MessageEnd {
            message: Box::new(Message::Assistant(message.clone())),
        });
        st.messages.push(Message::Assistant(message.clone()));
    });
    message
}

/// Follows the waits of one request: tells the subscribers when one starts, changes and ends.
#[derive(Default)]
struct WaitWatch {
    /// When the wait began: the wall clock (epoch ms) for what is told, the timer for the response's own time.
    since: Option<(u64, Instant)>,
    /// The time spent waiting, by the timer.
    total: Duration,
}

impl WaitWatch {
    fn started(&mut self, agent: &Agent, wait: RequestWait) {
        self.since.get_or_insert((ids::now_ms(), Instant::now()));
        agent.with(|st| {
            st.request_wait = Some(wait.clone());
            st.emit(&AgentEvent::RequestWait { wait });
        });
    }

    /// The wait is over, if there was one; `resumed` when the request was answered.
    fn ended(&mut self, agent: &Agent, resumed: bool) {
        let Some((since, timer)) = self.since.take() else {
            return;
        };
        self.total += timer.elapsed();
        agent.with(|st| {
            st.request_wait = None;
            st.emit(&AgentEvent::RequestWaitEnd {
                resumed,
                waited_ms: ids::now_ms().saturating_sub(since),
            });
        });
    }
}

/// Feeds the provider's events into `acc` until `done` / `error`, an early end of the stream, or abort. Returns how long
/// the request waited for a usage window or a refusal.
async fn stream_into(
    agent: &Agent,
    provider: &Arc<dyn spidair_types::Provider>,
    req: StreamRequest,
    cancel: &CancelToken,
    acc: &mut AssistantAccumulator,
    start_sent: &mut bool,
) -> Duration {
    let mut wait_watch = WaitWatch::default();
    let recorded = (
        acc.message().thinking_level.clone(),
        acc.message().request_settings.clone(),
    );
    let mut rx = provider.stream(req, cancel.clone());
    loop {
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                fail(acc, StopReason::Aborted, Error::Aborted.to_string());
                wait_watch.ended(agent, false);
                return wait_watch.total;
            }
            ev = rx.recv() => ev,
        };
        let Some(event) = event else {
            fail(
                acc,
                StopReason::Error,
                "provider stream ended without a result".to_owned(),
            );
            wait_watch.ended(agent, false);
            return wait_watch.total;
        };
        let event = match event {
            AssistantEvent::Waiting { wait } => {
                wait_watch.started(agent, wait);
                continue;
            }
            event => event,
        };
        if wait_watch.since.is_some() {
            wait_watch.ended(agent, !matches!(event, AssistantEvent::Error { .. }));
            // The response starts now, not when its request was first refused.
            acc.message_mut().timestamp = ids::now_ms();
        }
        if !*start_sent {
            *start_sent = true;
            let message = Box::new(Message::Assistant(acc.message().clone()));
            agent.with(|st| st.emit(&AgentEvent::MessageStart { message }));
        }
        acc.apply(&event);
        match event {
            AssistantEvent::Done { .. } | AssistantEvent::Error { .. } => {
                (acc.message_mut().thinking_level, acc.message_mut().request_settings) = recorded;
                return wait_watch.total;
            }
            AssistantEvent::Start => {}
            other => agent.with(|st| {
                st.emit(&AgentEvent::MessageUpdate {
                    assistant_message_event: other,
                });
            }),
        }
    }
}

/// A call of the batch: already decided, or running on its own task.
enum Slot {
    Ready(ToolOutput),
    Running(JoinHandle<(ToolOutput, Option<u64>)>, Answered),
}

/// The tool of `tools` that a call of `name` is for.
fn named_tool(name: &str, tools: [&[Arc<dyn Tool>]; 2]) -> Option<Arc<dyn Tool>> {
    let by = |name: &str| tools.into_iter().flatten().find(|t| t.definition().name == name);
    by(name).or_else(|| by(spidair_lazy::engine_tool(name)?)).cloned()
}

/// The calls as their tools' schemas read them: every reader -- the tool, the hook gate -- takes a `null` that only says
/// "not given" as absent (`spidair_types::without_nulls`). The assistant message keeps the call as the model sent it.
fn as_the_schemas_read(calls: &[ToolCall], find: impl Fn(&str) -> Option<Arc<dyn Tool>>) -> Vec<ToolCall> {
    calls
        .iter()
        .map(|call| {
            let mut call = call.clone();
            if let Some(tool) = find(&call.name) {
                call.arguments = without_nulls(call.arguments, &tool.definition().parameters);
            }
            call
        })
        .collect()
}

/// Runs the calls of one response in parallel, those of one queue ([`Tool::queue`]) one after another; results come back in
/// call order.
async fn execute_batch(
    agent: &Agent,
    calls: &[ToolCall],
    cancel: &CancelToken,
    truncated: bool,
) -> Vec<ToolResultMessage> {
    let (tools, lazy_tools, cwd, job_tool, hook) = agent.with(|st| {
        (
            st.cfg.tools.clone(),
            lazy::declared(&st.cfg),
            st.cfg.cwd.clone(),
            st.cfg.job_tool,
            st.cfg.tool_hook.clone(),
        )
    });
    // The batch's own token, a child of the run's: Esc cancels it (`Agent::interrupt_tools`) and the run goes on.
    let batch = cancel.child_token();
    agent.with(|st| st.tool_batch = Some(batch.clone()));
    // A tool by its declared name, else by the name Node's extensions give it (a resumed session's summary says
    // `vcc_recall`, which the engine serves as `recall`): the model's call runs and its result keeps the name it used.
    let find = |name: &str| -> Option<Arc<dyn Tool>> {
        named_tool(name, [&tools, &lazy_tools])
            .or_else(|| (job_tool && name == jobs::JOB_TOOL_NAME).then(|| Arc::new(JobTool(agent.downgrade())) as _))
    };
    let calls = as_the_schemas_read(calls, find);
    let calls = calls.as_slice();
    let mut slots = Vec::with_capacity(calls.len());
    let mut queues = HashMap::new();
    for call in calls {
        emit_start(agent, call);
        let tool = find(&call.name);
        let mut immediate = refusal(call, tool.is_some(), truncated, cancel);
        if let (None, Some(hook)) = (&immediate, &hook) {
            immediate = gate_then_before(hook.as_ref(), call, cancel).await;
        }
        let slot = match (immediate, tool) {
            (None, Some(tool)) => {
                let ctx = ToolContext {
                    cwd: cwd.clone(),
                    cancel: batch.child_token(),
                    updates: ToolUpdates::default(),
                };
                let answered = Answered::default();
                let run = run_call(
                    agent.clone(),
                    tool.clone(),
                    call.clone(),
                    ctx,
                    cancel.clone(),
                    answered.clone(),
                );
                let task = tokio::spawn(in_turn(tool.queue(&call.arguments), &mut queues, run));
                Slot::Running(task, answered)
            }
            (text, _) => {
                let out = ToolOutput::error(text.unwrap_or_default());
                emit_end(agent, call, &out, None);
                Slot::Ready(out)
            }
        };
        slots.push(slot);
    }
    let mut outs = Vec::with_capacity(calls.len());
    let mut durations = Vec::with_capacity(calls.len());
    for (call, slot) in calls.iter().zip(slots) {
        let (out, duration_ms) = match slot {
            Slot::Ready(out) => (out, None),
            Slot::Running(task, answered) => await_call(agent, call, task, &answered, &batch).await,
        };
        outs.push(out);
        durations.push(duration_ms);
    }
    if let Some(hook) = &hook {
        hook.after_batch(calls, &mut outs, cancel).await;
    }
    agent.with(|st| st.tool_batch = None);
    let mut results = Vec::with_capacity(calls.len());
    for ((call, out), duration_ms) in calls.iter().zip(outs).zip(durations) {
        if let Some(hook) = &hook {
            hook.after_call(&call.id, &call.name, &out);
        }
        let mut message = out.into_message(call.id.clone(), call.name.clone());
        message.duration_ms = duration_ms;
        results.push(message);
    }
    results
}

/// `run` once the call before it in `queue` has run, or its task was dropped. `ends` holds the end of each queue's last call:
/// a channel that closes with it.
fn in_turn<F: Future>(
    queue: Option<&'static str>,
    ends: &mut HashMap<&'static str, oneshot::Receiver<()>>,
    run: F,
) -> impl Future<Output = F::Output> + use<F> {
    let (ran, end) = oneshot::channel();
    let before = queue.and_then(|queue| ends.insert(queue, end));
    async move {
        if let Some(before) = before {
            before.await.ok();
        }
        let out = run.await;
        drop(ran);
        out
    }
}

/// How long a tool has, once the run is aborted, to return on its own (its partial result is kept) before its task is
/// dropped: a tool that ignores its cancel token (a request to a server that never answers) must not hold the turn. It is the
/// tool's time only: what the engine does with a result (the hook that hides secrets) can take as long on a busy machine.
const ABORT_GRACE: Duration = Duration::from_millis(500);

/// How a call ends: with its tool's own result, or cut loose. The first to claim it decides, so a call ends once.
#[derive(Clone, Default)]
struct Answered(Arc<AtomicBool>);

impl Answered {
    /// True for the first caller only.
    fn claim(&self) -> bool {
        !self.0.swap(true, Ordering::SeqCst)
    }
}

/// Waits for the task of a running call. When the run is aborted first, the tool gets [`ABORT_GRACE`] to return, then its
/// task is aborted and the call ends as "Operation aborted". A tool that returned in time keeps its result.
async fn await_call(
    agent: &Agent,
    call: &ToolCall,
    mut task: JoinHandle<(ToolOutput, Option<u64>)>,
    answered: &Answered,
    cancel: &CancelToken,
) -> (ToolOutput, Option<u64>) {
    let joined = |result: Result<(ToolOutput, Option<u64>), tokio::task::JoinError>| {
        result.unwrap_or_else(|e| {
            let out = ToolOutput::error(format!("tool {} failed: {e}", call.name));
            emit_end(agent, call, &out, None);
            (out, None)
        })
    };
    tokio::select! {
        biased;
        result = &mut task => return joined(result),
        () = cancel.cancelled() => {}
    }
    if let Ok(result) = tokio::time::timeout(ABORT_GRACE, &mut task).await {
        return joined(result);
    }
    if !answered.claim() {
        return joined(task.await);
    }
    task.abort();
    let out = ToolOutput::error("Operation aborted");
    emit_end(agent, call, &out, None);
    (out, None)
}

/// Emits one partial result of a call as its `tool_execution_update` (through the tool hook, if any).
fn forward_update(agent: &Agent, hook: Option<&Arc<dyn ToolHook>>, call: &ToolCall, partial: ToolOutput) {
    let partial = match hook {
        Some(hook) => hook.after_result(&call.id, &call.name, partial),
        None => partial,
    };
    agent.with(|st| {
        st.emit(&AgentEvent::ToolExecutionUpdate {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            partial_result: partial,
        });
    });
}

/// The tool keeps its update channel for its job (a subagent's run tree reaches the parent this way): the updates go on
/// as the job runs, and the channel closes when the job's task ends. Not into another conversation: after `/new` or
/// `/resume` the call is not there.
fn forward_late(
    agent: &Agent,
    hook: Option<Arc<dyn ToolHook>>,
    call: &ToolCall,
    mut rx: mpsc::UnboundedReceiver<ToolOutput>,
) {
    let (agent, call) = (agent.clone(), call.clone());
    let session = agent.with(|st| st.cfg.session_id.clone());
    spawn(async move {
        while let Some(partial) = rx.recv().await {
            if agent.with(|st| st.cfg.session_id == session || jobs::holds_call(&st.messages, &call.id)) {
                forward_update(&agent, hook.as_ref(), &call, partial);
            }
        }
    });
}

/// Why `call` must not run, before any hook: the response was cut off, the run is aborted, the arguments are invalid,
/// or the tool does not exist. `None`: the call may run.
fn refusal(call: &ToolCall, known: bool, truncated: bool, cancel: &CancelToken) -> Option<String> {
    if truncated {
        Some(format!(
            "Tool call \"{}\" was not executed: the response hit the output token limit, so its arguments may be truncated. Re-issue the tool call with complete arguments.",
            call.name
        ))
    } else if cancel.is_cancelled() {
        Some("Operation aborted".to_owned())
    } else if let Some(err) = &call.arguments_error {
        Some(format!("Invalid arguments for tool {}: {err}", call.name))
    } else if !call.arguments.is_object() {
        Some(format!(
            "Invalid arguments for tool {}: expected a JSON object",
            call.name
        ))
    } else if !known {
        Some(format!("Tool {} not found", call.name))
    } else {
        None
    }
}

/// The hook's checks of a call that may run: `gate` (cut short by the run's abort), then `before_call`. The refusal, or
/// `None` when the call may run. Auto-verify asks it too, so its command passes exactly what a bash call passes.
pub async fn gate_then_before(hook: &dyn ToolHook, call: &ToolCall, cancel: &CancelToken) -> Option<String> {
    let gated = tokio::select! {
        biased;
        () = cancel.cancelled() => Some("Operation aborted".to_owned()),
        verdict = hook.gate(&call.id, &call.name, &call.arguments) => verdict.err(),
    };
    gated.or_else(|| hook.before_call(&call.id, &call.name, &call.arguments).err())
}

fn emit_start(agent: &Agent, call: &ToolCall) {
    agent.with(|st| {
        st.emit(&AgentEvent::ToolExecutionStart {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            args: call.arguments.clone(),
        });
    });
}

fn emit_end(agent: &Agent, call: &ToolCall, out: &ToolOutput, duration_ms: Option<u64>) {
    agent.with(|st| {
        st.emit(&AgentEvent::ToolExecutionEnd {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            result: out.clone(),
            duration_ms,
        });
    });
}

/// Runs one call, forwarding its partial output as `tool_execution_update`.
async fn run_call(
    agent: Agent,
    tool: Arc<dyn Tool>,
    call: ToolCall,
    mut ctx: ToolContext,
    run: CancelToken,
    answered: Answered,
) -> (ToolOutput, Option<u64>) {
    let started = Instant::now();
    let cancel = ctx.cancel.clone();
    let (updates, mut rx) = ToolUpdates::channel();
    ctx.updates = updates
        .with_run(run)
        .with_preempt(agent.preempt_flag())
        .with_input(agent.input_flag());
    let hook = agent.with(|st| st.cfg.tool_hook.clone());
    let forward = |partial: ToolOutput| forward_update(&agent, hook.as_ref(), &call, partial);
    let mut fut = tool.execute(call.id.clone(), call.arguments.clone(), ctx);
    let result = loop {
        tokio::select! {
            biased;
            Some(partial) = rx.recv() => forward(partial),
            r = &mut fut => break r,
        }
    };
    let in_time = answered.claim();
    while let Ok(partial) = rx.try_recv() {
        forward(partial);
    }
    let out = match result {
        Ok(ToolOutcome::Done(out)) => out,
        Ok(ToolOutcome::Pending(job)) => {
            forward_late(&agent, hook.clone(), &call, rx);
            // A subagent's result is a job message, and a call the operator interrupted hands its job over at once: the
            // turn goes on now, not after the grace.
            let grace = if !job.delegated && !cancel.is_cancelled() {
                agent.with(|st| st.cfg.job_grace)
            } else {
                Duration::ZERO
            };
            match jobs::await_grace(job, grace, &cancel).await {
                Ok(out) => out,
                Err(job) => jobs::register(&agent, job, &call),
            }
        }
        Err(Error::Aborted) => ToolOutput::error("Operation aborted"),
        Err(e) => ToolOutput::error(e.to_string()),
    };
    let out = match hook {
        Some(hook) => hook.after_result(&call.id, &call.name, out),
        None => out,
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).ok();
    if in_time {
        emit_end(&agent, &call, &out, duration_ms);
    }
    (out, duration_ms)
}
