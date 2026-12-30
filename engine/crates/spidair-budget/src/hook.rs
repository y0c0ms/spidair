//! The budget as an agent lifecycle hook: starts a run per prompt, refuses turns over the limits, reports warnings.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use spidair_agent::LifecycleHook;
use spidair_types::{ModelCost, Usage};

use crate::budget::Budget;
use crate::commitments::Commitments;
use crate::limits::Limits;

/// Receives each warning or stop message, e.g. to print it on stderr or show it in the TUI.
pub type Notifier = Arc<dyn Fn(String) + Send + Sync>;

/// A [`Budget`] wired into the agent loop.
///
/// Each submitted prompt starts a run (the run scope resets, the session scope keeps counting). Before each model
/// request the limits are checked: a reached limit ends the run with the budget message. After each model response,
/// tool-calling ones included, its usage is recorded and each due warning goes to the notifier once.
pub struct BudgetHook {
    budget: Mutex<Budget>,
    /// The run limits checked before each request: set at construction, changed while running by [`Self::set_run`].
    run: Mutex<Limits>,
    session: Limits,
    price: Option<ModelCost>,
    notifier: Notifier,
    commitments: Commitments,
}

impl BudgetHook {
    /// A hook enforcing `run` per prompt and `session` over all prompts. `price` prices turns whose cost the provider
    /// did not report; without it such turns are cost-unknown (see [`crate::Meter::cost_unknown_turns`]).
    pub fn new(run: Limits, session: Limits, price: Option<ModelCost>, notifier: Notifier) -> Self {
        Self {
            budget: Mutex::new(Budget::new()),
            run: Mutex::new(run),
            session,
            price,
            notifier,
            commitments: Commitments::default(),
        }
    }

    /// Counts `commitments` (what this process has reserved for its children, see [`Commitments`]) as spent in every
    /// check, so a process cannot spend what it has promised away.
    #[must_use]
    pub fn with_commitments(mut self, commitments: Commitments) -> Self {
        self.commitments = commitments;
        self
    }

    /// Replaces the run limits from the next check on: a running process whose parent raised or lowered its allocation
    /// takes the new limits at once, not at its next start.
    pub fn set_run(&self, run: Limits) {
        *self.run.lock().unwrap_or_else(PoisonError::into_inner) = run;
    }

    /// The run limits the next check uses.
    fn run_limits(&self) -> Limits {
        *self.run.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What is left for a child run now: the smaller of what the run and the session leave, axis by axis (see
    /// [`Budget::remaining`]).
    pub fn remaining(&self) -> Limits {
        let run = self.run_limits();
        let committed = self.commitments.get();
        let budget = self.lock();
        budget
            .remaining_with(&run, &committed)
            .min_with(&budget.session_remaining_with(&self.session, &committed))
    }

    /// A copy of the budget as it is now (for reports and for narrowing child runs with [`Budget::remaining`]).
    pub fn snapshot(&self) -> Budget {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Budget> {
        self.budget.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl LifecycleHook for BudgetHook {
    // Not when a prompt is only queued: a follow-up sent during a run would give that run a fresh budget.
    fn run_start(&self) {
        self.lock().start_run_after(self.commitments.spent());
    }

    fn before_turn(&self, _turn: u32) -> Result<(), String> {
        let run = self.run_limits();
        self.lock()
            .before_turn_with(&run, &self.session, &self.commitments.get())
    }

    fn after_response(&self, _turn: u32, usage: &Usage) {
        let run = self.run_limits();
        let notices = self.lock().on_turn(usage, self.price.as_ref(), &run, &self.session);
        for notice in notices {
            (self.notifier)(notice.message);
        }
    }
}
