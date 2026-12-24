//! Turn, token and cost budgets for the spidair engine.
//!
//! [`Budget`] is pure logic. [`BudgetHook`] is the agent adapter: it calls [`Budget::before_turn`] before each model
//! request and [`Budget::on_turn`] after each response. The CLI parses `--max-turns`, `--max-tokens` and `--max-cost` with
//! [`parse_tokens`] and [`parse_cost`].
//!
//! Two scopes: the **run** (one user prompt, reset by [`Budget::start_run`]) and the **session** (accumulates over
//! every run). A limit is checked in both; a limit reached at 80% warns once, a limit reached at 100% stops the run.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod budget;
mod commitments;
mod error;
mod hook;
mod limits;
mod meter;
mod parse;

pub use budget::Budget;
pub use commitments::{Commitment, Commitments};
pub use error::BudgetError;
pub use hook::{BudgetHook, Notifier};
pub use limits::Limits;
pub use meter::{Kind, Meter, Notice, Status, WARN_PERCENT};
pub use parse::{parse_cost, parse_tokens};
