//! Run and session budgets: the two scopes a turn is metered in, and the check before each model request.

use spidair_types::{ModelCost, Usage};

use crate::commitments::Commitment;
use crate::limits::Limits;
use crate::meter::{Kind, Meter, Notice, Status};

/// Turn, token and cost meters for the current run and the whole session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Budget {
    run: Meter,
    session: Meter,
    /// What the children had spent when the run began: earlier runs paid for it, so the run scope does not count it.
    before: Commitment,
}

impl Budget {
    /// A fresh budget: nothing spent in the session or the run.
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts a new run (a new user prompt): the run meter is reset, the session meter keeps its totals.
    pub fn start_run(&mut self) {
        self.start_run_after(Commitment::default());
    }

    /// [`Budget::start_run`] when the children have spent `spent` already (see [`crate::Commitments::spent`]): the run
    /// scope counts only what is committed beyond that, which is the open allocations and the spend from now on. The
    /// session scope counts everything.
    pub fn start_run_after(&mut self, spent: Commitment) {
        self.run = Meter::default();
        self.before = spent;
    }

    /// The part of `committed` that the current run pays for.
    fn of_this_run(&self, committed: &Commitment) -> Commitment {
        Commitment {
            tokens: committed.tokens.saturating_sub(self.before.tokens),
            cost_usd: (committed.cost_usd - self.before.cost_usd).max(0.0),
        }
    }

    /// The meter of the current run.
    pub fn run(&self) -> &Meter {
        &self.run
    }

    /// The meter of the session.
    pub fn session(&self) -> &Meter {
        &self.session
    }

    /// Records one model response in both scopes and returns the warnings that are due, run first. The limits are
    /// those of the run and of the session (see [`Limits::for_child`] for narrowed child limits).
    pub fn on_turn(
        &mut self,
        usage: &Usage,
        price: Option<&ModelCost>,
        run_limits: &Limits,
        session_limits: &Limits,
    ) -> Vec<Notice> {
        self.run.record_turn(usage, price);
        self.session.record_turn(usage, price);
        let mut out = Vec::new();
        // The run meter starts at zero for each prompt, so the first cost-unknown turn of a run is the only one to say so.
        if self.run.cost_unknown_turns() == 1 {
            out.extend(unenforced_cost(run_limits, session_limits));
        }
        out.extend(self.run.take_new_warnings(run_limits));
        out.extend(self.session.take_new_warnings(session_limits));
        out
    }

    /// Checks both scopes before a model request. `Err` names the scope that is over its limit, and the request must
    /// not be sent.
    pub fn before_turn(&self, run_limits: &Limits, session_limits: &Limits) -> Result<(), String> {
        self.before_turn_with(run_limits, session_limits, &Commitment::default())
    }

    /// [`Budget::before_turn`] with `committed` counted as spent (see [`crate::Commitments`]).
    pub fn before_turn_with(
        &self,
        run_limits: &Limits,
        session_limits: &Limits,
        committed: &Commitment,
    ) -> Result<(), String> {
        for (scope, meter, limits, committed) in [
            ("run", &self.run, run_limits, self.of_this_run(committed)),
            ("session", &self.session, session_limits, *committed),
        ] {
            if let Status::Exceeded(n) = meter.with_commitment(&committed).check(limits) {
                return Err(format!("{scope} {}", n.message));
            }
        }
        Ok(())
    }
}

/// The notice that a cost limit cannot be enforced, when one is set for either scope.
fn unenforced_cost(run_limits: &Limits, session_limits: &Limits) -> Option<Notice> {
    let limit = run_limits.max_cost_usd.or(session_limits.max_cost_usd)?;
    Some(Notice {
        kind: Kind::Cost,
        used: 0.0,
        limit,
        message: "budget: cost limit cannot be enforced: model has no price".to_owned(),
    })
}

impl Budget {
    /// What is left of `limits` in the run scope once `committed` is counted as spent. An axis without a limit stays
    /// unlimited; a spent axis is `Some(0)`, which [`Limits::validate`] rejects: a caller that hands the remainder on
    /// must refuse to start the child while any axis is `Some(0)`.
    pub fn remaining(&self, limits: &Limits) -> Limits {
        self.remaining_with(limits, &Commitment::default())
    }

    /// [`Budget::remaining`] with `committed` counted as spent (see [`crate::Commitments`]).
    pub fn remaining_with(&self, limits: &Limits, committed: &Commitment) -> Limits {
        left(&self.run, limits, &self.of_this_run(committed))
    }

    /// [`Budget::remaining_with`] in the session scope: what is left of the session limits `limits`.
    pub fn session_remaining_with(&self, limits: &Limits, committed: &Commitment) -> Limits {
        left(&self.session, limits, committed)
    }
}

/// What `meter` leaves of `limits` with `committed` counted as spent.
fn left(meter: &Meter, limits: &Limits, committed: &Commitment) -> Limits {
    Limits {
        max_turns: limits.max_turns.map(|n| n.saturating_sub(meter.turns())),
        max_tokens: limits
            .max_tokens
            .map(|n| n.saturating_sub(meter.tokens().saturating_add(committed.tokens))),
        max_cost_usd: limits
            .max_cost_usd
            .map(|n| (n - meter.cost_usd() - committed.cost_usd).max(0.0)),
    }
}
