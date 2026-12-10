//! Errors of limit validation and CLI value parsing.

use thiserror::Error;

/// A rejected limit or CLI value.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum BudgetError {
    /// A limit of zero would stop the run before its first turn.
    #[error("{0} must be greater than 0")]
    ZeroLimit(&'static str),
    /// A cost limit that is NaN, infinite or negative.
    #[error("cost limit must be a finite, non-negative number of dollars, got {0}")]
    InvalidCost(f64),
    /// A CLI value that does not parse as a token count or a dollar amount.
    #[error("invalid {what} {input:?}: {reason}")]
    InvalidValue {
        /// What was parsed (`token count` or `cost`).
        what: &'static str,
        /// The text as given.
        input: String,
        /// Why it was rejected.
        reason: &'static str,
    },
}
