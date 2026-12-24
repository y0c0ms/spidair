//! The one decide-after-yield function both `/loop` and away call, and the facts it reads.
//!
//! The caller gathers the [`Facts`] of one yield and gets back what to do next. The order is fixed, and it is the
//! order of the reasons an operator can see:
//!
//! 1. `aborted`: the run was interrupted, so no loop survives it.
//! 2. `paused`: the loop is paused, and its state stands as it is; nothing is submitted.
//! 3. the caller's condition verdict: it ran the `--until` / `--while` command this round (or away ran nothing).
//! 4. the caller's own stop rule (`plan`): away's todo list is done or all blocked.
//! 5. the bound: a spent count or a passed deadline.
//! 6. the stall rule: [`MAX_UNCHANGED_ROUNDS`](crate::stall::MAX_UNCHANGED_ROUNDS) rounds in a row with the same
//!    progress fingerprint.
//! 7. otherwise continue.
//!
//! The engine owns whether and when; the caller owns the wording of the continuation ([`Facts::next`]).

use crate::condition::Verdict;
use crate::limit::Bound;
use crate::stall::{StallTracker, stalled};

/// The notice of an aborted run.
const ABORTED: &str = "The run was aborted. Loop mode disabled.";
/// The notice of a condition cancelled mid-run.
const CONDITION_CANCELLED: &str = "Loop condition cancelled. Loop mode disabled.";
/// The notice of a spent count.
const COUNT_REACHED: &str = "Loop limit reached. Loop mode disabled.";
/// The notice of a passed deadline.
const TIME_REACHED: &str = "Loop time limit reached. Loop mode disabled.";
/// What [`Decision::Wait`] says while the loop is paused.
const PAUSED: &str = "the loop is paused";

/// Why a loop/away continuation stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The iteration bound was used up.
    Count,
    /// The time bound's deadline passed.
    Duration,
    /// The `--until` / `--while` condition answered stop, or could not answer at all.
    Condition,
    /// The progress fingerprint did not change.
    Stall,
    /// The caller's own rule fired (away: the todo list is done or all blocked).
    Plan,
    /// The run, or the condition command, was aborted.
    Aborted,
    /// A condition command could not run, or its output could not be read.
    Error,
}

impl Cause {
    /// The wire name of the cause, as the notice details carry it: `count`, `duration`, `condition`, `stall`, `plan`,
    /// `aborted`, `error`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Duration => "duration",
            Self::Condition => "condition",
            Self::Stall => "stall",
            Self::Plan => "plan",
            Self::Aborted => "aborted",
            Self::Error => "error",
        }
    }
}

/// A stop: what the notice says and why. `text` ends with what to do (`Loop mode disabled.`), because the notice is
/// the only place the operator sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// Why loop mode ended.
    pub cause: Cause,
    /// The sentence the notice shows.
    pub text: String,
}

impl Stop {
    /// A stop with the notice text the caller (or this crate) wrote.
    pub fn new(cause: Cause, text: impl Into<String>) -> Self {
        Self {
            cause,
            text: text.into(),
        }
    }
}

/// What to do after a run yielded (the agent stopped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Submit this text and run again.
    Continue(String),
    /// Let the run end: something outside (a job, a subagent, the usage limit, away mode) will wake the agent.
    Wait(String),
    /// Stop, with the reason the notice shows.
    Stop(Stop),
}

/// The facts of one yield, gathered by the caller (away reads the todo list, the host runs the condition command).
#[derive(Debug, Clone)]
pub struct Facts<'a> {
    /// The run was interrupted; no loop survives it.
    pub aborted: bool,
    /// The loop is paused; the state stands and nothing is submitted.
    pub paused: bool,
    /// The caller's own stop rule fired (away: the todo list is done or blocked).
    pub plan: Option<Stop>,
    /// The caller's condition verdict for this round, when it ran one.
    pub condition: Option<Verdict>,
    /// The progress fingerprint the stall rule compares (empty string = no progress signal: never stalled).
    pub fingerprint: &'a str,
    /// The text to submit when the engine continues. The caller owns the wording (the loop prompt can be replaced at
    /// runtime, away builds its nudge from the todo list); the engine owns whether and when.
    pub next: String,
}

/// The engine: the bound, the stall tracker and the round count.
#[derive(Debug, Clone, Default)]
pub struct Engine {
    /// The bound, when the operator typed one.
    bound: Option<Bound>,
    /// The unchanged-progress state.
    stall: StallTracker,
    /// How many continuations this engine allowed.
    rounds: u32,
}

impl Engine {
    /// An engine over `bound` (a running bound, so `None` is an unbounded loop), with no round behind it.
    pub fn new(bound: Option<Bound>) -> Self {
        Self {
            bound,
            ..Self::default()
        }
    }

    /// How many continuations this engine allowed, so `/loop 10` shows `1/10` right after the first one.
    pub fn rounds(&self) -> u32 {
        self.rounds
    }

    /// The running bound, when there is one.
    pub fn bound(&self) -> Option<&Bound> {
        self.bound.as_ref()
    }

    /// The unchanged-progress state.
    pub fn stall(&self) -> &StallTracker {
        &self.stall
    }

    /// The unchanged-progress state, for a caller that records a fingerprint without counting a round (away records one
    /// when it asks for the list and when everything is done).
    pub fn stall_mut(&mut self) -> &mut StallTracker {
        &mut self.stall
    }

    /// The footer's bound text (`3/10`, `4m left`); `None` without a bound.
    pub fn label(&self, now_ms: f64) -> Option<String> {
        self.bound.as_ref().map(|bound| bound.label(now_ms))
    }

    /// Decide what follows a yield. Order: abort, pause, the caller's condition, the caller's plan stop, the bound,
    /// the stall rule, then continue (see the module docs).
    pub fn decide_after_yield(&mut self, facts: Facts<'_>, now_ms: f64) -> Decision {
        if facts.aborted {
            return Decision::Stop(Stop::new(Cause::Aborted, ABORTED));
        }
        if facts.paused {
            return Decision::Wait(PAUSED.to_owned());
        }
        if let Some(decision) = condition_decision(facts.condition) {
            return decision;
        }
        if let Some(stop) = facts.plan {
            return Decision::Stop(stop);
        }
        if let Some(stop) = self.bound_stop(now_ms) {
            return Decision::Stop(stop);
        }
        if let Some(stop) = self.stall_stop(facts.fingerprint) {
            return Decision::Stop(stop);
        }
        self.rounds += 1;
        Decision::Continue(facts.next)
    }

    /// The bound's answer for this round: up already, or out of rounds.
    fn bound_stop(&mut self, now_ms: f64) -> Option<Stop> {
        let bound = self.bound.as_mut()?;
        if bound.reached(now_ms) {
            return Some(match *bound {
                Bound::Iterations { .. } => Stop::new(Cause::Count, COUNT_REACHED),
                Bound::Duration { .. } => Stop::new(Cause::Duration, TIME_REACHED),
            });
        }
        if bound.take_round(now_ms) {
            None
        } else {
            Some(Stop::new(Cause::Count, COUNT_REACHED))
        }
    }

    /// One round of the unchanged-progress rule; an empty fingerprint is not a signal and is left unobserved.
    fn stall_stop(&mut self, fingerprint: &str) -> Option<Stop> {
        if fingerprint.is_empty() {
            return None;
        }
        let rounds = self.stall.observe(fingerprint);
        stalled(rounds).then(|| {
            Stop::new(
                Cause::Stall,
                format!("No progress across {rounds} rounds. Loop mode disabled."),
            )
        })
    }
}

/// The caller's condition verdict, when it ran the command this round: `None` continues.
fn condition_decision(condition: Option<Verdict>) -> Option<Decision> {
    match condition? {
        Verdict::Continue => None,
        Verdict::Stop(stop) => Some(Decision::Stop(stop)),
        Verdict::Aborted => Some(Decision::Stop(Stop::new(Cause::Aborted, CONDITION_CANCELLED))),
    }
}
