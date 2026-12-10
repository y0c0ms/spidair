//! Per-run and per-session limits, validated, and the narrowing rules for child runs.

use serde::{Deserialize, Serialize};

use crate::error::BudgetError;

/// Limits on a run or a session. `None` means no limit on that axis.
///
/// Deserializing validates the values: a zero limit or a cost that is NaN, infinite or negative is an error.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", try_from = "RawLimits")]
pub struct Limits {
    /// Most model turns (requests).
    pub max_turns: Option<u32>,
    /// Most tokens: input (uncached) + output + cache writes. Cache reads are not counted.
    pub max_tokens: Option<u64>,
    /// Most dollars spent.
    #[serde(rename = "maxCost")]
    pub max_cost_usd: Option<f64>,
}

/// Unknown keys are errors: a misspelt limit (`maxTurn`) must not silently mean "no limit".
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    #[serde(rename = "maxTurns")]
    turns: Option<u32>,
    #[serde(rename = "maxTokens")]
    tokens: Option<u64>,
    #[serde(rename = "maxCost")]
    cost: Option<f64>,
}

impl TryFrom<RawLimits> for Limits {
    type Error = BudgetError;

    fn try_from(raw: RawLimits) -> Result<Self, Self::Error> {
        let limits = Self {
            max_turns: raw.turns,
            max_tokens: raw.tokens,
            max_cost_usd: raw.cost,
        };
        limits.validate()?;
        Ok(limits)
    }
}

impl Limits {
    /// No limits at all.
    pub const NONE: Self = Self {
        max_turns: None,
        max_tokens: None,
        max_cost_usd: None,
    };

    /// Checks that no limit is zero and every cost is finite and non-negative.
    pub fn validate(&self) -> Result<(), BudgetError> {
        if self.max_turns == Some(0) {
            return Err(BudgetError::ZeroLimit("max turns"));
        }
        if self.max_tokens == Some(0) {
            return Err(BudgetError::ZeroLimit("max tokens"));
        }
        if let Some(cost) = self.max_cost_usd {
            if !cost.is_finite() || cost < 0.0 {
                return Err(BudgetError::InvalidCost(cost));
            }
            if cost <= 0.0 {
                return Err(BudgetError::ZeroLimit("max cost"));
            }
        }
        Ok(())
    }

    /// The stricter of `self` and `parent`, per field. A missing field takes the other side's value, so a child
    /// can narrow a limit the parent sets but never widen it.
    #[must_use]
    pub fn min_with(&self, parent: &Self) -> Self {
        Self {
            max_turns: min_opt(self.max_turns, parent.max_turns),
            max_tokens: min_opt(self.max_tokens, parent.max_tokens),
            max_cost_usd: min_opt_f64(self.max_cost_usd, parent.max_cost_usd),
        }
    }

    /// The limits of a child run: its own limits, narrowed by what the parent has left (`parent_remaining`).
    #[must_use]
    pub fn for_child(child_own: &Self, parent_remaining: &Self) -> Self {
        child_own.min_with(parent_remaining)
    }
}

fn min_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

fn min_opt_f64(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}
