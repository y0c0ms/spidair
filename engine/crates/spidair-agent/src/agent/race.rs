//! Randomised schedules of the agent's shared state, with `shuttle`: the agent itself runs (its turn loop, queues, jobs and
//! compaction), with a scheduling point before each lock of its state (see `spidair_testkit::race`). What the operator, a
//! host or a finished job does at the same moment is a task of its own.
//!
//! Each invariant has the shape it was found broken in next to it, which the exploration must find.

use std::sync::atomic::{AtomicUsize, Ordering};

use spidair_testkit::race;
use spidair_types::{
    AssistantEvent, AssistantMessage, ContentBlock, Job, StopReason, StreamRequest, ToolCall, ToolContext, ToolOutcome,
    ToolOutput, ToolUpdates,
};

use super::*;
use crate::compaction::Compaction;
use crate::jobs;

/// Answers every request, a moment later, with the same event.
struct Answers {
    event: AssistantEvent,
    requests: AtomicUsize,
}

impl Answers {
    fn with(message: AssistantMessage, reason: StopReason) -> Arc<Self> {
        let message = Box::new(AssistantMessage {
            stop_reason: reason,
            ..message
        });
        let event = if reason == StopReason::Error {
            AssistantEvent::Error {
                reason,
                message,
                retryable: false,
            }
        } else {
            AssistantEvent::Done { reason, message }
        };
        Arc::new(Self {
            event,
            requests: AtomicUsize::new(0),
        })
    }

    fn done() -> Arc<Self> {
        Self::with(AssistantMessage::default(), StopReason::Stop)
    }

    fn usage_limit() -> Arc<Self> {
        let message = AssistantMessage {
            error_message: Some("429 rate_limit_error: try again in 30 minutes".into()),
            ..AssistantMessage::default()
        };
        Self::with(message, StopReason::Error)
    }
}

impl Provider for Answers {
    fn stream(&self, _req: StreamRequest, _cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel(1);
        let event = self.event.clone();
        race::spawn(async move {
            race::point();
            let _ = tx.send(event).await;
        });
        rx
    }
}

/// A compaction that takes a moment and keeps the conversation as it is.
struct Kept;

impl Compaction for Kept {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            race::point();
            if cancel.is_cancelled() {
                return Err(Error::Aborted);
            }
            Ok(CompactOutcome {
                messages: messages.to_vec(),
                summary: String::new(),
                tokens_before: 0,
                first_kept_entry_id: None,
            })
        })
    }
}

fn agent_on(provider: Arc<Answers>) -> Agent {
    let mut cfg = AgentConfig::new(provider, Model::default());
    cfg.compaction = Some(Arc::new(Kept));
    Agent::new(cfg)
}

/// Runs `work` on `agent` as a task of its own, at some moment.
fn beside<T: Send + 'static>(
    agent: &Agent,
    work: impl FnOnce(&Agent) -> T + Send + 'static,
) -> shuttle::future::JoinHandle<T> {
    let agent = agent.clone();
    race::spawn(async move {
        race::some_time(20).await;
        work(&agent)
    })
}

impl State {
    /// The messages that wait for a run.
    fn waiting(&self) -> usize {
        self.steering.len() + self.follow_up.len() + self.deliveries.len()
    }
}

/// The agent is idle, and nothing waits that only a next prompt would send.
async fn settled(agent: &Agent) {
    agent.wait_idle().await;
    let waiting = agent.with(|st| st.waiting());
    assert_eq!(waiting, 0, "a message was left on an idle agent");
}

/// The message with `text` is in the conversation, and an answer follows it.
fn assert_answered(agent: &Agent, text: &str) {
    let messages = agent.messages();
    let answered = messages
        .iter()
        .skip_while(|m| !format!("{m:?}").contains(text))
        .any(|m| matches!(m, Message::Assistant(_)));
    assert!(answered, "{text:?} got no answer: {messages:?}");
}

// A message that is sent while a run ends.

/// A run is under way while `send` sends another message: whichever comes first, the message gets its answer.
async fn sent_as_the_run_ends(send: fn(&Agent, Message)) {
    let agent = agent_on(Answers::done());
    agent.start(UserMessage::new("first"));
    let sender = beside(&agent, move |agent| send(agent, UserMessage::new("second").into()));
    sender.await.expect("the sender");
    settled(&agent).await;
    assert_answered(&agent, "second");
}

#[test]
fn a_message_sent_as_the_run_ends_is_answered() {
    race::explore(|| sent_as_the_run_ends(|agent, message| assert!(agent.steer_or_start(message))));
    race::explore(|| sent_as_the_run_ends(|agent, message| assert!(agent.start(message))));
}

/// What the Todo tab's answer, an extension's message and the RPC `prompt` did: the check and the queueing are two steps.
#[test]
#[should_panic(expected = "a message was left on an idle agent")]
fn asking_whether_the_agent_is_idle_first_is_found_by_exploration() {
    race::find(|| {
        sent_as_the_run_ends(|agent, message| {
            if agent.is_idle() {
                agent.start(message);
            } else {
                agent.steer(message);
            }
        })
    });
}

// A message that is sent, or a job that ends, while a compaction has the agent.

/// `compact` runs while a prompt is sent and a job's result comes in.
async fn during_a_compaction<F>(compact: fn(Agent) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let agent = agent_on(Answers::done());
    let compaction = race::spawn(compact(agent.clone()));
    let prompt = beside(&agent, |agent| {
        agent.steer_or_start(UserMessage::new("go on"));
    });
    let job = beside(&agent, |agent| {
        agent.deliver(jobs::recovered_result("job-1", "bash", &ToolOutput::text(RESULT)));
    });
    for task in [compaction, prompt, job] {
        task.await.expect("a task");
    }
    settled(&agent).await;
    assert_answered(&agent, "go on");
    assert_answered(&agent, RESULT);
}

#[test]
fn what_comes_in_during_a_compaction_is_answered_when_it_ends() {
    race::explore(|| {
        during_a_compaction(|agent| async move {
            let _ = agent.compact().await;
        })
    });
}

/// The end of a compaction as it was: the agent is idle again, and nobody looks at the queues.
async fn compact_and_leave_the_queues(agent: Agent) {
    let Ok((compaction, cancel)) = agent.take_for_compaction() else {
        return;
    };
    let _ = agent.run_compaction(compaction.as_ref(), cancel).await;
    agent.with(|st| st.run = None);
    agent.inner.busy.send_replace(false);
}

#[test]
#[should_panic(expected = "a message was left on an idle agent")]
fn a_compaction_that_leaves_the_queues_alone_is_found_by_exploration() {
    race::find(|| during_a_compaction(compact_and_leave_the_queues));
}

/// `abort`, then the wait for an idle agent, as the RPC `abort` and `new_session` do: a prompt that was queued behind the
/// compaction does not start a run of its own when the cancelled compaction ends.
#[test]
fn an_aborted_compaction_starts_no_run() {
    race::explore(|| async {
        let provider = Answers::done();
        let agent = agent_on(Arc::clone(&provider));
        let compacting = agent.clone();
        let compaction = race::spawn(async move {
            let _ = compacting.compact().await;
        });
        race::some_time(5).await;
        agent.start(UserMessage::new("go on"));
        race::some_time(5).await;
        agent.abort();
        let asked = provider.requests.load(Ordering::SeqCst);
        agent.wait_idle().await;
        compaction.await.expect("the compaction");
        agent.wait_idle().await;
        assert_eq!(
            provider.requests.load(Ordering::SeqCst),
            asked,
            "a request after the abort"
        );
    });
}

/// A compaction that ends only when it is cancelled: what runs beside it surely meets it.
struct UntilCancelled;

impl Compaction for UntilCancelled {
    fn threshold(&self, _model: &Model) -> Option<u64> {
        None
    }

    fn compact<'a>(&'a self, _messages: &'a [Message], cancel: CancelToken) -> BoxFuture<'a, Result<CompactOutcome>> {
        Box::pin(async move {
            while !cancel.is_cancelled() {
                race::some_time(1).await;
            }
            Err(Error::Aborted)
        })
    }
}

/// `new_session` takes the agent over while a compaction runs with a prompt queued behind it: the prompt is not run
/// first, in the conversation that is being left, with `take_over` waiting for all of it.
#[test]
fn a_take_over_during_a_compaction_starts_no_queued_run() {
    race::explore(|| async {
        let provider = Answers::done();
        let mut cfg = AgentConfig::new(Arc::clone(&provider) as Arc<dyn Provider>, Model::default());
        cfg.compaction = Some(Arc::new(UntilCancelled));
        let agent = Agent::new(cfg);
        let compacting = agent.clone();
        let compaction = race::spawn(async move {
            let _ = compacting.compact().await;
        });
        while agent.is_idle() {
            race::some_time(1).await;
        }
        agent.start(UserMessage::new("go on"));
        let held = agent.take_over().await;
        assert_eq!(provider.requests.load(Ordering::SeqCst), 0, "the queued prompt ran");
        agent.clear_queues();
        drop(held);
        compaction.await.expect("the compaction");
        agent.wait_idle().await;
    });
}

// Esc while a tool batch ends.

/// Esc comes as the run takes the steers for its next turn. What still waits when Esc has returned goes on waiting: it is
/// sent as the next run (`Agent::abort_and_send_queued`), not lost in the aborted one.
async fn esc_as_the_steers_are_taken(take: fn(&Agent, &CancelToken) -> Vec<Message>) {
    let agent = agent_on(Answers::done());
    let cancel = CancelToken::new();
    agent.with(|st| {
        st.run = Some(cancel.clone());
        st.queue_steer(UserMessage::new("do this instead").into());
    });
    let running = agent.clone();
    let taking = race::spawn(async move { take(&running, &cancel) });
    agent.abort();
    let waiting = agent.with(|st| st.waiting());
    let taken = taking.await.expect("the run");
    assert!(
        waiting == 0 || taken.is_empty(),
        "a steer was taken into the aborted run"
    );
    let left = agent.with(|st| st.waiting());
    assert_eq!(left + taken.len(), 1, "the steer is lost");
}

#[test]
fn esc_leaves_the_queued_steers_to_the_next_run() {
    race::explore_all(|| esc_as_the_steers_are_taken(crate::turn::steering_for_next_turn));
}

#[test]
#[should_panic(expected = "a steer was taken into the aborted run")]
fn asking_for_the_abort_before_the_lock_is_found_by_exploration() {
    race::explore_all(|| {
        esc_as_the_steers_are_taken(|agent, cancel| {
            if cancel.is_cancelled() {
                return Vec::new();
            }
            agent.with(State::take_steering)
        })
    });
}

// A prompt right after a run that ended on a usage limit.

/// The run ends on a usage limit, and a host that waits for its end sends the next prompt at once.
async fn prompt_after_a_usage_limit(run: fn(&Agent)) {
    let agent = agent_on(Answers::usage_limit());
    run(&agent);
    agent.wait_idle().await;
    // From here on the provider answers again, so only the first run can have scheduled a resume.
    agent.set_provider(Answers::done());
    agent.start(UserMessage::new("something else"));
    agent.wait_idle().await;
    race::quiet().await;
    assert_eq!(
        agent.pending_resume(),
        None,
        "the old task would be resumed after the new prompt"
    );
}

#[test]
fn a_prompt_after_a_usage_limit_cancels_the_resume() {
    // With no prompt after it, the run is to be resumed: there is something to cancel.
    race::explore(|| async {
        let agent = agent_on(Answers::usage_limit());
        agent.start(UserMessage::new("the task"));
        agent.wait_idle().await;
        race::quiet().await;
        assert!(agent.pending_resume().is_some(), "no resume was scheduled");
    });
    race::explore(|| prompt_after_a_usage_limit(|agent| assert!(agent.start(UserMessage::new("the task")))));
}

/// The end of a run as it was: the count of the user's inputs is read once the run has ended, so a prompt in between is not
/// seen as one.
fn end_then_read_the_inputs(agent: &Agent) {
    agent.with(|st| agent.end_run(st, &[]));
    let error = "429 rate_limit_error: try again in 30 minutes".to_owned();
    let limit = agent.with(|st| usage_wait::Limit::ended_run(st, error));
    usage_wait::after_run(agent, Some(limit));
}

#[test]
#[should_panic(expected = "the old task would be resumed after the new prompt")]
fn reading_the_inputs_after_the_run_is_found_by_exploration() {
    race::find(|| {
        prompt_after_a_usage_limit(|agent| {
            agent.with(|st| st.run = Some(CancelToken::new()));
            agent.inner.busy.send_replace(true);
            beside(agent, end_then_read_the_inputs);
        })
    });
}

// The hand-over of a restart.

/// The restart's message comes while a run is active. The command loop takes the queues for the new engine, the stop runs in
/// a task of its own, and the operator's next message comes in before it. The message is carried, it reaches the
/// conversation, or the operator is told that it was not sent.
async fn prompt_during_a_hand_over(take: fn(&Agent) -> (Vec<Message>, Vec<Message>)) {
    const TYPED: &str = "one more thing";
    let agent = agent_on(Answers::done());
    agent.start(UserMessage::new("first"));
    race::some_time(10).await;
    let carried = take(&agent);
    let stopping = agent.clone();
    let stop = race::spawn(async move { stopping.halt(Duration::from_secs(10)).await });
    let told = !agent.steer_or_start(UserMessage::new(TYPED));
    stop.await.expect("the stop");
    let kept = format!("{carried:?} {:?}", agent.messages()).contains(TYPED);
    assert!(told || kept, "a message was dropped without a word");
}

#[test]
fn a_message_during_a_hand_over_is_carried_or_refused() {
    race::explore(|| prompt_during_a_hand_over(Agent::take_for_hand_over));
}

/// The queues taken as they were: the agent goes on taking messages until the stop.
#[test]
#[should_panic(expected = "a message was dropped without a word")]
fn queues_taken_from_an_agent_that_goes_on_are_found_by_exploration() {
    race::find(|| {
        prompt_during_a_hand_over(|agent| {
            agent.with(|st| (st.steering.drain(..).collect(), st.follow_up.drain(..).collect()))
        })
    });
}

// Background jobs.

const RESULT: &str = "the build is green";

fn call() -> ToolCall {
    ToolCall::new("call-1", "bash", serde_json::json!({}))
}

/// The engine stops for a restart while a tool call moves to the background: no job outlives the stop.
async fn a_call_goes_to_the_background_during_the_stop(stop: impl AsyncFn(&Agent), register: fn(&Agent, Job)) {
    let agent = agent_on(Answers::done());
    let (job, tool) = Job::new("a build");
    let cancelled = job.cancel.clone();
    // The tool stops its process when it is cancelled, then drops its side of the job.
    race::spawn(async move {
        tool.cancel.cancelled().await;
        drop(tool);
    });
    let registering = beside(&agent, move |agent| register(agent, job));
    race::some_time(10).await;
    stop(&agent).await;
    registering.await.expect("the call");
    assert!(cancelled.is_cancelled(), "a job runs on after the stop");
    assert!(
        agent.jobs().iter().all(|job| job.status == JobStatus::Cancelled),
        "a job is recorded as running after the stop"
    );
    race::quiet().await;
}

fn register(agent: &Agent, job: Job) {
    jobs::register(agent, job, &call());
}

#[test]
fn a_job_registered_during_the_stop_is_cancelled() {
    race::explore(|| {
        a_call_goes_to_the_background_during_the_stop(
            async |agent: &Agent| agent.halt(Duration::from_secs(10)).await,
            register,
        )
    });
}

/// The stop and the registration as they were: the stop cancels the jobs it finds, and a registration does not see it.
#[test]
#[should_panic(expected = "a job runs on after the stop")]
fn a_registration_that_does_not_see_the_stop_is_found_by_exploration() {
    race::find(|| {
        a_call_goes_to_the_background_during_the_stop(
            async |agent: &Agent| agent.with(|st| jobs::cancel_all(agent, st, "job cancelled: the engine restarts")),
            register,
        )
    });
}

/// The result of a job reaches the model exactly once, whether the model waits for it, asks for its state, or does nothing
/// as it ends.
#[test]
fn a_jobs_result_reaches_the_model_exactly_once() {
    race::explore(|| a_job_ends_while_the_model(&["wait", "status"]));
    race::explore(|| a_job_ends_while_the_model(&["status"]));
    race::explore(|| a_job_ends_while_the_model(&[]));
}

/// A job ends in a turn in which the model makes the `job` calls `actions`.
async fn a_job_ends_while_the_model(actions: &'static [&'static str]) {
    let agent = agent_on(Answers::done());
    let (job, tool) = Job::new("a build");
    let id = job.id.clone();
    jobs::register(&agent, job, &call());
    // The agent is in a turn, whose `job` calls these are.
    let turn = CancelToken::new();
    agent.with(|st| st.run = Some(turn.clone()));
    let ends = race::spawn(async move {
        race::some_time(10).await;
        tool.complete(ToolOutput::text(RESULT));
    });
    let asks: Vec<_> = actions
        .iter()
        .map(|action| {
            let (job_tool, id) = (jobs::JobTool(agent.downgrade()), id.clone());
            race::spawn(async move { usize::from(ask(&job_tool, action, &id).await.contains(RESULT)) })
        })
        .collect();
    let mut seen = 0;
    for ask in asks {
        seen += ask.await.expect("a call");
    }
    ends.await.expect("the job");
    race::quiet().await;
    // What waits is sent with the next request, so it counts as told.
    let queued = agent.with(|st| st.deliveries.len());
    assert!(seen + queued >= 1, "the result reached nobody");
    assert!(queued == 0 || seen == 0, "the result is told again");
    assert!(queued <= 1, "the result is queued {queued} times");
}

/// What the model reads after a `job` call.
async fn ask(job_tool: &jobs::JobTool, action: &str, id: &str) -> String {
    let args = serde_json::json!({"action": action, "id": id});
    let ctx = ToolContext {
        cwd: std::path::PathBuf::new(),
        cancel: CancelToken::new(),
        updates: ToolUpdates::default(),
    };
    match job_tool.execute("call-2".into(), args, ctx).await {
        Ok(ToolOutcome::Done(out)) => format!("{:?}", out.content),
        other => panic!("{other:?}"),
    }
}

// Another session in place of the one that is open.

/// Answers like [`Answers`], and notes the session of each request that carries the job's result.
struct Sessions(Mutex<Vec<Option<String>>>);

impl Provider for Sessions {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        if format!("{:?}", req.messages).contains(RESULT) {
            let mut told = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            told.push(req.session_id.clone());
        }
        Answers::done().stream(req, cancel)
    }
}

/// `/new` while a background job of session `a` ends. The new session never hears of it, and `a` does when it is back.
///
/// Returns whether `a` has the result at the end.
async fn a_switch_while_a_job_ends<H: 'static>(
    settle: impl AsyncFn(&Agent) -> H,
    exchange: impl Fn(&Agent, &str, Vec<Message>),
) -> bool {
    let provider = Arc::new(Sessions(Mutex::default()));
    let mut cfg = AgentConfig::new(Arc::clone(&provider) as Arc<dyn Provider>, Model::default());
    cfg.session_id = Some("a".into());
    let agent = Agent::new(cfg);
    let (job, tool) = Job::new("a build");
    jobs::register(&agent, job, &call());
    race::spawn(async move {
        race::some_time(20).await;
        tool.complete(ToolOutput::text(RESULT));
    });
    let held = settle(&agent).await;
    // The host opens the other session's file.
    race::pause().await;
    // The conversation holds the call of the job, as a real one does.
    let mut of_a = agent.messages();
    of_a.insert(
        0,
        Message::Assistant(AssistantMessage {
            content: vec![ContentBlock::ToolCall(call())],
            ..AssistantMessage::default()
        }),
    );
    agent.replace_messages(of_a);
    race::pause().await;
    let of_a = agent.messages();
    exchange(&agent, "b", Vec::new());
    drop(held);
    race::quiet().await;
    agent.wait_idle().await;
    let in_b = format!("{:?}", agent.messages());
    assert!(!in_b.contains(RESULT), "the result is in the other session");
    // Back again.
    let held = agent.take_over().await;
    exchange(&agent, "a", of_a);
    drop(held);
    race::quiet().await;
    agent.wait_idle().await;
    let told = provider.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert!(
        told.iter().all(|session| session.as_deref() == Some("a")),
        "a run went on in the other session"
    );
    format!("{:?}", agent.messages()).contains(RESULT)
}

fn one_step(agent: &Agent, id: &str, messages: Vec<Message>) {
    agent.switch_conversation(Some(id.into()), messages, true);
}

/// The prompt of the run a job's result meets.
const FIRST_PROMPT: &str = "the first prompt";

/// Records each request that carries the job's result: its session, and whether [`FIRST_PROMPT`] is in it. `answer`: answer it at once (a run that takes
/// the result ends); else hold every request open until it is cancelled, so a run stays active until the take-over
/// cancels it.
struct Requests {
    told: Mutex<Vec<(Option<String>, bool)>>,
    held: Mutex<Vec<mpsc::Sender<AssistantEvent>>>,
    answer: bool,
}

impl Provider for Requests {
    fn stream(&self, req: StreamRequest, cancel: CancelToken) -> mpsc::Receiver<AssistantEvent> {
        let sent = format!("{:?}", req.messages);
        if sent.contains(RESULT) {
            self.told
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((req.session_id.clone(), sent.contains(FIRST_PROMPT)));
            if self.answer {
                return Answers::done().stream(req, cancel);
            }
        }
        let (tx, rx) = mpsc::channel(1);
        self.held.lock().unwrap_or_else(PoisonError::into_inner).push(tx);
        rx
    }
}

/// A job of the same conversation ends while `take_over` holds the agent, and nothing replaces the conversation: the
/// result reaches the model in a run of its own accord, once. `with_compaction`: the take-over interrupts a compaction
/// whose release ends the run.
#[expect(
    clippy::cognitive_complexity,
    reason = "the test sets up the job, the run or compaction, and the take-over in one sequence"
)]
async fn a_job_in_a_same_session_take_over_reaches_the_model(with_compaction: bool) {
    let provider = Arc::new(Requests {
        told: Mutex::default(),
        held: Mutex::default(),
        answer: true,
    });
    let mut cfg = AgentConfig::new(Arc::clone(&provider) as Arc<dyn Provider>, Model::default());
    cfg.session_id = Some("a".into());
    if with_compaction {
        cfg.compaction = Some(Arc::new(UntilCancelled));
    }
    let agent = Agent::new(cfg);
    let (job, tool) = Job::new("a build");
    jobs::register(&agent, job, &call());
    let mut completing = None;
    let compaction = if with_compaction {
        // The job ends while the compaction is under way, before the take-over releases it: the release finds the
        // wish already made.
        let compacting = agent.clone();
        let task = race::spawn(async move {
            let _ = compacting.compact().await;
        });
        while agent.is_idle() {
            race::some_time(1).await;
        }
        tool.complete(ToolOutput::text(RESULT));
        while agent.with(|st| st.deliveries.is_empty()) {
            race::some_time(1).await;
        }
        Some(task)
    } else {
        completing = Some(race::spawn(async move {
            race::some_time(20).await;
            tool.complete(ToolOutput::text(RESULT));
        }));
        agent.start(UserMessage::new(FIRST_PROMPT));
        None
    };
    let taking = agent.clone();
    let held = race::spawn(async move { taking.take_over().await });
    let held = held.await.expect("the take-over");
    // The same conversation stays: nothing is replaced.
    drop(held);
    race::quiet().await;
    agent.wait_idle().await;
    if let Some(task) = compaction {
        task.await.expect("the compaction");
    }
    if let Some(task) = completing {
        task.await.expect("the job");
    }
    race::quiet().await;
    agent.wait_idle().await;
    let told = provider.told.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let results = agent
        .messages()
        .iter()
        .filter(|m| jobs::job_result_id(m).is_some())
        .count();
    assert_eq!(results, 1, "the conversation holds the result once");
    // The job may end before the first prompt is started: then its own run carries the result, and the prompt's run,
    // queued behind it, carries it again as history. Never two requests of the same kind: that is a second delivery.
    let with_prompt = told.iter().filter(|(_, prompt)| *prompt).count();
    let without = told.len() - with_prompt;
    assert!(
        !told.is_empty() && with_prompt <= 1 && without <= 1,
        "the result must reach the model once: {told:?}"
    );
    assert!(
        told.iter().all(|(session, _)| session.as_deref() == Some("a")),
        "{told:?}"
    );
}

/// A job result that ends while a take-over of the same conversation holds the agent still starts a run when the
/// hand-over is dropped: the agent does not stand still waiting for a job it was told of.
/// A prompt that comes in while a take-over holds the agent; `with_switch`: another conversation takes its place
/// before the drop. Returns the sessions of the requests that carried the prompt.
async fn a_prompt_during_a_take_over(with_switch: bool) -> Vec<Option<String>> {
    let provider = Arc::new(Requests {
        told: Mutex::default(),
        held: Mutex::default(),
        answer: true,
    });
    let mut cfg = AgentConfig::new(Arc::clone(&provider) as Arc<dyn Provider>, Model::default());
    cfg.session_id = Some("a".into());
    let agent = Agent::new(cfg);
    agent.start(UserMessage::new("first"));
    let taking = agent.clone();
    let held = race::spawn(async move { taking.take_over().await });
    race::some_time(5).await;
    assert!(agent.steer_or_start(UserMessage::new(RESULT)));
    let held = held.await.expect("the take-over");
    if with_switch {
        agent.switch_conversation(Some("b".into()), Vec::new(), true);
    }
    drop(held);
    race::quiet().await;
    agent.wait_idle().await;
    let told = provider.told.lock().unwrap_or_else(PoisonError::into_inner).clone();
    told.into_iter().map(|(session, _)| session).collect()
}

/// A prompt that comes in while a take-over of the same conversation holds the agent is sent once, after the drop.
#[test]
fn a_prompt_during_a_same_session_take_over_is_sent_once() {
    race::explore(|| async {
        let told = a_prompt_during_a_take_over(false).await;
        assert_eq!(told, [Some("a".to_owned())], "the prompt was sent in the session");
    });
}

/// A prompt that comes in while a take-over to another conversation holds the agent starts no run: the new
/// conversation does not get it, and the old one does not run it either.
#[test]
fn a_prompt_during_a_take_over_to_another_session_starts_no_run() {
    race::explore(|| async {
        let told = a_prompt_during_a_take_over(true).await;
        assert!(told.is_empty(), "the prompt started a run: {told:?}");
    });
}

#[test]
fn a_job_result_during_a_same_session_take_over_starts_a_run_once() {
    race::explore(|| a_job_in_a_same_session_take_over_reaches_the_model(false));
    race::explore(|| a_job_in_a_same_session_take_over_reaches_the_model(true));
}

/// A job result that ends between a run's end and the take-over starts no run in the conversation being left: the
/// agent is idle for that moment, and the take-over has already said another conversation is coming.
#[test]
fn a_job_result_during_a_take_over_starts_no_run_in_the_left_session() {
    race::explore(|| async {
        let provider = Arc::new(Requests {
            told: Mutex::default(),
            held: Mutex::default(),
            answer: false,
        });
        let mut cfg = AgentConfig::new(Arc::clone(&provider) as Arc<dyn Provider>, Model::default());
        cfg.session_id = Some("a".into());
        let agent = Agent::new(cfg);
        let (job, tool) = Job::new("a build");
        jobs::register(&agent, job, &call());
        let waiting = agent.clone();
        race::spawn(async move {
            while waiting.with(|st| st.taking) == 0 {
                race::some_time(1).await;
            }
            race::some_time(20).await;
            tool.complete(ToolOutput::text(RESULT));
        });
        agent.start(UserMessage::new("first"));
        let taking = agent.clone();
        let held = race::spawn(async move { taking.take_over().await });
        let held = held.await.expect("the take-over");
        agent.switch_conversation(Some("b".into()), Vec::new(), true);
        drop(held);
        race::quiet().await;
        agent.wait_idle().await;
        let told = provider.told.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert!(
            told.iter().all(|(session, _)| session.as_deref() != Some("a")),
            "a run started in the session being left"
        );
    });
}

#[test]
fn a_job_that_ends_during_a_switch_stays_with_its_session() {
    race::explore(|| async {
        let told = a_switch_while_a_job_ends(Agent::take_over, one_step).await;
        assert!(told, "the result never came back to its own session");
    });
}

/// The id first and the messages after it: a job that ends in between finds its call in the conversation that goes.
#[test]
#[should_panic(expected = "the other session")]
fn an_exchange_in_two_steps_is_found_by_exploration() {
    race::find(|| async {
        a_switch_while_a_job_ends(Agent::take_over, |agent: &Agent, id: &str, messages: Vec<Message>| {
            agent.set_session_id(Some(id.into()));
            agent.replace_messages(messages);
        })
        .await;
    });
}

#[test]
#[should_panic(expected = "the other session")]
fn an_idle_agent_that_nobody_holds_is_found_by_exploration() {
    race::find(|| async {
        let abort = async |agent: &Agent| {
            agent.abort();
            agent.wait_idle().await;
        };
        a_switch_while_a_job_ends(abort, one_step).await;
    });
}
