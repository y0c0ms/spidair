//! The usage-limit wait (port of `extensions/usage-wait/index.ts`): a run that ends on a provider's usage limit waits
//! for the reset, then one turn starts that continues the work. The wait is a tokio task that a [`CancelToken`]
//! cancels. User input, [`Agent::cancel_usage_wait`], switching the wait off and shutdown drop a pending resume.
//! Transient errors never reach this module: the provider's request driver already retries them.

use std::sync::Weak;
use std::time::Duration;

use spidair_types::{
    AssistantMessage, BoxFuture, CancelToken, CustomMessage, Extra, Message, UserContent, WAIT_TOO_LONG_KEY, ids,
};

use crate::agent::{Agent, Inner, State, spawn};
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
    /// A run has ended on a limit whose reset is not known yet: a resume may follow.
    deciding: bool,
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

/// A usage limit that ended a run.
pub(crate) struct Limit {
    /// The error text of the run's last response.
    text: String,
    /// The user's inputs when the run ended.
    inputs: u64,
}

impl Limit {
    /// The limit `text` of the run that ends now, under the lock that ends it. Until [`after_run`] has looked at it a resume
    /// is expected.
    pub(crate) fn ended_run(st: &mut State, text: String) -> Self {
        st.usage.deciding = true;
        Self {
            text,
            inputs: st.usage.inputs,
        }
    }
}

/// The error text when `message` ended a run on a usage limit and the wait is on; `None` otherwise.
pub(crate) fn limit_of(st: &State, message: &AssistantMessage) -> Option<String> {
    // A reset past the longest wait was reported as such: the user was told that nothing waits.
    if !st.cfg.usage_wait
        || message.extra.contains_key(WAIT_TOO_LONG_KEY)
        || !is_usage_limit(message, st.cfg.model.context_window)
    {
        return None;
    }
    message.error_message.clone()
}

/// Called once a run has ended (after its `agent_end`). `limit` is the usage limit the run ended on: the reset is found,
/// then the resume is scheduled, unless the user has sent something since the run ended. Any other end ends the episode,
/// unless a resume is pending.
pub(crate) fn after_run(agent: &Agent, limit: Option<Limit>) {
    agent.with(|st| st.usage.note = None);
    let Some(Limit { text, inputs }) = limit else {
        agent.with(|st| {
            if st.usage.pending.is_none() {
                reset_episode(st);
            }
        });
        return;
    };
    let (source, provider) = agent.with(|st| (st.cfg.usage_source.clone(), st.cfg.model.provider.clone()));
    match source {
        // No usage source: the reset comes from the error text or a probe, decided at once.
        None => agent.with(|st| {
            st.usage.deciding = false;
            decide_unless_input_since(agent, st, inputs, &text, &[]);
        }),
        Some(source) => {
            let weak = agent.downgrade();
            spawn(async move {
                let windows = source.windows(&provider).await;
                let Some(agent) = Agent::from_weak(&weak) else { return };
                agent.with(|st| {
                    st.usage.deciding = false;
                    decide_unless_input_since(&agent, st, inputs, &text, &windows);
                });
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
    let cap = longest_wait_ms(st.cfg.longest_wait);
    match episode_verdict(&mut st.usage, now_ms(), text, windows, cap) {
        Verdict::Resume(plan) => schedule(agent, st, plan),
        Verdict::GiveUp(why) => give_up(st, &why),
    }
}

/// The longest wait of an episode: [`MAX_WAIT_MS`], or the user's own longest wait when that is shorter.
fn longest_wait_ms(set: Option<Duration>) -> i64 {
    set.and_then(|d| i64::try_from(d.as_millis()).ok())
        .map_or(MAX_WAIT_MS, |ms| ms.min(MAX_WAIT_MS))
}

/// What the episode does with a limit seen at `now`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Resume(ResumePlan),
    GiveUp(String),
}

/// The episode's verdict for a limit seen at `now` (epoch ms): the resume is planned from the usage windows or the
/// error text, unless the resumes in a row are used up or the reset is past the wait cap counted from the episode's
/// first limit (which is recorded here when this is the first).
pub(crate) fn episode_verdict(
    wait: &mut WaitState,
    now: i64,
    text: &str,
    windows: &[UsageWindow],
    cap: i64,
) -> Verdict {
    if wait.resumes >= MAX_CYCLES {
        return Verdict::GiveUp(format!("the limit was hit again after {MAX_CYCLES} resumes"));
    }
    let plan = plan_resume(windows, text, now, wait.resumes);
    let since = *wait.since.get_or_insert(now);
    if plan.at - since > cap {
        return Verdict::GiveUp(format!(
            "the reset is at {}, past the {} h wait cap",
            clock_time(plan.at),
            cap / 3_600_000
        ));
    }
    Verdict::Resume(plan)
}

/// [`decide`] for a run that ended at input count `epoch`: a user input since then has taken over.
fn decide_unless_input_since(agent: &Agent, st: &mut State, epoch: u64, text: &str, windows: &[UsageWindow]) {
    if st.usage.inputs == epoch {
        decide(agent, st, text, windows);
    }
}

fn schedule(agent: &Agent, st: &mut State, plan: ResumePlan) {
    drop_pending(st);
    let cancel = CancelToken::new();
    st.usage.pending = Some(Pending {
        plan,
        cancel: cancel.clone(),
    });
    spawn(wait(agent.downgrade(), cancel, u64::try_from(plan.at).unwrap_or(0)));
}

/// Sleeps until the wall clock shows `at` (epoch ms; a machine that slept past it goes on seconds after it wakes up), unless
/// the resume is cancelled first; then fires.
async fn wait(weak: Weak<Inner>, cancel: CancelToken, at: u64) {
    tokio::select! {
        biased;
        () = cancel.cancelled() => return,
        () = spidair_provider::sleep_until(at, ids::now_ms) => {}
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

impl WaitState {
    /// A resume is scheduled, or the reset of a limit is being looked up.
    pub(crate) fn resume_expected(&self) -> bool {
        self.pending.is_some() || self.deciding
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage_limit::parse_iso_ms;

    const RESET_CAP_ISO_NOW: &str = "2026-11-25T12:00:00Z";

    fn now() -> i64 {
        parse_iso_ms(RESET_CAP_ISO_NOW).unwrap()
    }

    fn window_resetting_at(at: &str) -> UsageWindow {
        UsageWindow {
            label: "5h window".into(),
            utilization_pct: 100.0,
            resets_at: Some(at.into()),
            detail: None,
        }
    }

    #[test]
    fn a_reset_exactly_at_the_wait_cap_is_waited_for_and_one_millisecond_past_it_is_not() {
        // The resume fires one margin after the reset: 19:59:00 + 60 s is exactly the cap of 8 h from 12:00.
        let at_cap = [window_resetting_at("2026-11-25T19:59:00Z")];
        let verdict = episode_verdict(&mut WaitState::default(), now(), "", &at_cap, MAX_WAIT_MS);
        assert!(matches!(verdict, Verdict::Resume(_)), "{verdict:?}");

        let past_cap = [window_resetting_at("2026-11-25T19:59:00.001Z")];
        let verdict = episode_verdict(&mut WaitState::default(), now(), "", &past_cap, MAX_WAIT_MS);
        assert!(
            matches!(verdict, Verdict::GiveUp(ref why) if why.contains("past the 8 h wait cap")),
            "{verdict:?}"
        );
    }

    #[test]
    fn the_wait_cap_counts_from_the_first_limit_of_the_episode() {
        let mut wait = WaitState::default();
        let first = episode_verdict(&mut wait, now(), "", &[], MAX_WAIT_MS);
        assert!(matches!(first, Verdict::Resume(_)), "{first:?}");
        // An hour later the reset is 7 h 2 min away, but the episode has waited 8 h 2 min by then.
        let later = [window_resetting_at("2026-11-25T20:01:00Z")];
        let verdict = episode_verdict(&mut wait, now() + 3_600_000, "", &later, MAX_WAIT_MS);
        assert!(
            matches!(verdict, Verdict::GiveUp(ref why) if why.contains("past the 8 h wait cap")),
            "{verdict:?}"
        );
    }

    #[test]
    fn the_resume_is_refused_once_the_resumes_in_a_row_reach_the_cycle_limit() {
        let mut wait = WaitState {
            resumes: MAX_CYCLES - 1,
            ..WaitState::default()
        };
        assert!(matches!(
            episode_verdict(&mut wait, now(), "", &[], MAX_WAIT_MS),
            Verdict::Resume(_)
        ));
        wait.resumes = MAX_CYCLES;
        let verdict = episode_verdict(&mut wait, now(), "", &[], MAX_WAIT_MS);
        assert_eq!(
            verdict,
            Verdict::GiveUp(format!("the limit was hit again after {MAX_CYCLES} resumes"))
        );
    }

    #[test]
    fn a_shorter_longest_wait_of_the_user_is_kept() {
        assert_eq!(longest_wait_ms(Some(Duration::from_hours(167))), MAX_WAIT_MS);
        assert_eq!(longest_wait_ms(None), MAX_WAIT_MS);
        let cap = longest_wait_ms(Some(Duration::from_hours(1)));
        let in_two_hours = [window_resetting_at("2026-11-25T14:00:00Z")];
        let verdict = episode_verdict(&mut WaitState::default(), now(), "", &in_two_hours, cap);
        assert!(
            matches!(verdict, Verdict::GiveUp(ref why) if why.contains("past the 1 h wait cap")),
            "{verdict:?}"
        );
    }
}
