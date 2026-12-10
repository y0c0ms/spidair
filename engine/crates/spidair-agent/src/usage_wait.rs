//! The usage-limit wait (port of `extensions/usage-wait/index.ts`): a run that ends on a provider's usage limit waits
//! for the reset, then one turn starts that continues the work. The wait is a tokio task that a [`CancelToken`]
//! cancels. User input, [`Agent::cancel_usage_wait`], switching the wait off and shutdown drop a pending resume.
//! Transient errors never reach this module: the provider's request driver already retries them.

use std::sync::Weak;
use std::time::Duration;

use spidair_types::{AssistantMessage, BoxFuture, CancelToken, CustomMessage, Extra, Message, UserContent, ids};
use tokio::time::Instant;

use crate::agent::{Agent, Inner, State};
use crate::usage_limit::{
    MAX_CYCLES, MAX_WAIT_MS, ResumePlan, ResumeSource, UsageWindow, clock_time, is_usage_limit, plan_resume,
    resume_status,
};

/// `customType` of the message that starts the resumed turn.
pub(crate) const USAGE_WAIT_TYPE: &str = "usage_wait";
const RESUME_TEXT: &str = "The provider's usage limit has reset. Continue the previous task from where it stopped; do not repeat finished steps.";

/// The usage windows of a provider (the Claude subscription's 5-hour window, ...). The live lookup is not part of the
/// engine: the host injects an implementation through [`crate::AgentConfig::usage_source`].
pub trait UsageSource: Send + Sync {
    /// The usage windows of `provider`, asked once per limit that ends a run.
    fn windows(&self, provider: &str) -> BoxFuture<'_, Vec<UsageWindow>>;
}

/// A resume that is waiting: when it fires and where its time came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingResume {
    /// When the resume fires, epoch ms.
    pub at: i64,
    /// Where the reset time came from.
    pub source: ResumeSource,
}

struct Pending {
    plan: ResumePlan,
    cancel: CancelToken,
}

/// Wait state behind the agent's lock.
#[derive(Default)]
pub(crate) struct WaitState {
    pending: Option<Pending>,
    /// Resumes sent in a row (reset when a run ends without a limit, or the wait gives up).
    resumes: u32,
    /// When the episode's first limit was seen, epoch ms: the wait cap counts the total wait from there.
    since: Option<i64>,
    /// The note of the last give-up (the run ended on the limit and nothing resumes).
    note: Option<String>,
    /// Bumped by every user input, so a lookup that was started before the input does not schedule after it.
    inputs: u64,
}

fn now_ms() -> i64 {
    i64::try_from(ids::now_ms()).unwrap_or(i64::MAX)
}

/// The `custom` message that starts the resumed turn.
fn resume_message(now: i64) -> Message {
    Message::Custom(CustomMessage {
        custom_type: USAGE_WAIT_TYPE.to_owned(),
        content: UserContent::Text(RESUME_TEXT.to_owned()),
        display: true,
        details: None,
        timestamp: u64::try_from(now).unwrap_or(0),
        extra: Extra::new(),
    })
}

/// The error text when `message` ended a run on a usage limit and the wait is on; `None` otherwise.
pub(crate) fn limit_of(st: &State, message: &AssistantMessage) -> Option<String> {
    if !st.cfg.usage_wait || !is_usage_limit(message, st.cfg.model.context_window) {
        return None;
    }
    message.error_message.clone()
}

/// Called once a run has ended (after its `agent_end`). `limit` is the error text of a run that ended on a usage
/// limit: the reset is found, then the resume is scheduled. Any other end ends the episode, unless a resume is
/// pending.
pub(crate) fn after_run(agent: &Agent, limit: Option<String>) {
    agent.with(|st| st.usage.note = None);
    let Some(text) = limit else {
        agent.with(|st| {
            if st.usage.pending.is_none() {
                reset_episode(st);
            }
        });
        return;
    };
    let (source, provider, epoch) = agent.with(|st| {
        (
            st.cfg.usage_source.clone(),
            st.cfg.model.provider.clone(),
            st.usage.inputs,
        )
    });
    match source {
        // No usage source: the reset comes from the error text or a probe, decided at once.
        None => agent.with(|st| decide(agent, st, &text, &[])),
        Some(source) => {
            let weak = agent.downgrade();
            tokio::spawn(async move {
                let windows = source.windows(&provider).await;
                let Some(agent) = Agent::from_weak(&weak) else { return };
                agent.with(|st| decide_unless_input_since(&agent, st, epoch, &text, &windows));
            });
        }
    }
}

/// A user message arrived: a pending resume is dropped.
pub(crate) fn on_input(st: &mut State) {
    st.usage.inputs += 1;
    cancel(st);
}

/// Drops the pending resume (shutdown). True when one was pending.
pub(crate) fn drop_pending(st: &mut State) -> bool {
    st.usage.pending.take().map(|p| p.cancel.cancel()).is_some()
}

/// Drops the pending resume and ends the episode. True when one was pending.
fn cancel(st: &mut State) -> bool {
    let dropped = drop_pending(st);
    if dropped {
        reset_episode(st);
    }
    dropped
}

/// The limit episode is over: no resumes in a row, no first-limit time.
fn reset_episode(st: &mut State) {
    st.usage.resumes = 0;
    st.usage.since = None;
}

/// Ends the episode without a resume. The run already ended with the limit error; the note says why it did not wait.
fn give_up(st: &mut State, why: &str) {
    reset_episode(st);
    st.usage.note = Some(format!("usage-wait: not resuming, {why}. Continue by hand."));
}

/// The reset is known: schedule the resume, or give up after [`MAX_CYCLES`] resumes in a row or when the reset is
/// past [`MAX_WAIT_MS`] from the episode's first limit.
fn decide(agent: &Agent, st: &mut State, text: &str, windows: &[UsageWindow]) {
    if st.usage.resumes >= MAX_CYCLES {
        give_up(st, &format!("the limit was hit again after {MAX_CYCLES} resumes"));
        return;
    }
    let plan = plan_resume(windows, text, now_ms(), st.usage.resumes);
    let since = *st.usage.since.get_or_insert_with(now_ms);
    if plan.at - since > MAX_WAIT_MS {
        give_up(
            st,
            &format!(
                "the reset is at {}, past the {} h wait cap",
                clock_time(plan.at),
                MAX_WAIT_MS / 3_600_000
            ),
        );
        return;
    }
    schedule(agent, st, plan);
}

/// [`decide`] for a lookup that started at input count `epoch`: a user input since then has taken over.
fn decide_unless_input_since(agent: &Agent, st: &mut State, epoch: u64, text: &str, windows: &[UsageWindow]) {
    if st.usage.inputs == epoch {
        decide(agent, st, text, windows);
    }
}

fn schedule(agent: &Agent, st: &mut State, plan: ResumePlan) {
    drop_pending(st);
    let cancel = CancelToken::new();
    let wait_ms = u64::try_from((plan.at - now_ms()).max(0)).unwrap_or(0);
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    st.usage.pending = Some(Pending {
        plan,
        cancel: cancel.clone(),
    });
    tokio::spawn(wait(agent.downgrade(), cancel, deadline));
}

/// Sleeps until the deadline, unless the resume is cancelled first; then fires.
async fn wait(weak: Weak<Inner>, cancel: CancelToken, deadline: Instant) {
    tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        () = tokio::time::sleep_until(deadline) => {}
    }
    if let Some(agent) = Agent::from_weak(&weak) {
        fire(&agent, &cancel);
    }
}

/// The timer is due: send the resume if the agent is idle. A busy agent already has work going; nothing is sent.
fn fire(agent: &Agent, cancel: &CancelToken) {
    agent.with(|st| {
        if cancel.is_cancelled() {
            return;
        }
        st.usage.pending = None;
        if agent.is_idle() {
            st.usage.resumes += 1;
            agent.start_run(st, vec![resume_message(now_ms())]);
        }
    });
}

impl Agent {
    /// The resume that waits for the usage limit to reset, if any.
    pub fn pending_resume(&self) -> Option<PendingResume> {
        self.with(|st| {
            st.usage.pending.as_ref().map(|p| PendingResume {
                at: p.plan.at,
                source: p.plan.source,
            })
        })
    }

    /// The status line of a pending resume, e.g. "usage limit · resuming 14:05 (in 2h13m)"; `None` when none waits.
    pub fn usage_wait_status(&self) -> Option<String> {
        self.pending_resume().map(|p| resume_status(p.at, now_ms()))
    }

    /// The note of the last usage-limit give-up (e.g. "usage-wait: not resuming, the reset is at 14:05, past the 8 h
    /// wait cap. Continue by hand."), `None` when the last limit was waited for or no limit ended a run.
    pub fn usage_wait_note(&self) -> Option<String> {
        self.with(|st| st.usage.note.clone())
    }

    /// Drops a pending usage-limit resume (the user's `/usage-wait cancel`). False when none is pending.
    pub fn cancel_usage_wait(&self) -> bool {
        self.with(cancel)
    }

    /// Turns the usage-limit wait on or off (on by default). Off drops a pending resume at once.
    pub fn set_usage_wait_enabled(&self, enabled: bool) {
        self.with(|st| {
            st.cfg.usage_wait = enabled;
            if !enabled {
                cancel(st);
            }
        });
    }
}
