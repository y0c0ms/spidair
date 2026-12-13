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
    run: Limits,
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
            run,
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

    /// What is left of the run limit for a child run now (see [`Budget::remaining`]).
    pub fn remaining(&self) -> Limits {
        self.lock().remaining_with(&self.run, &self.commitments.get())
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
    fn prompt_submit(&self, _prompt: &str) -> Result<(), String> {
        self.lock().start_run();
        Ok(())
    }

    fn before_turn(&self, _turn: u32) -> Result<(), String> {
        self.lock()
            .before_turn_with(&self.run, &self.session, &self.commitments.get())
    }

    fn after_response(&self, _turn: u32, usage: &Usage) {
        let notices = self
            .lock()
            .on_turn(usage, self.price.as_ref(), &self.run, &self.session);
        for notice in notices {
            (self.notifier)(notice.message);
        }
    }
}
