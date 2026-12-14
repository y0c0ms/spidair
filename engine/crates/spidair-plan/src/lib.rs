//! Plan mode for the spidair engine: a read-only state the tool gate enforces, a conservative bash classifier, the
//! `propose_plan` tool and its approval handoff.
//!
//! Wiring: put a [`PlanGate`] in the tool hooks and a [`ProposePlan`] among the tools, both over one [`PlanMode`];
//! add [`PLAN_PROMPT_SECTION`] to the system prompt while plan mode is on. Extension and MCP tools are refused while
//! planning unless listed in [`READ_ONLY_TOOLS`].

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod classify;
mod gate;
mod prompt;
mod propose;
mod state;

pub use classify::{Verdict, classify_bash};
pub use gate::{PlanGate, READ_ONLY_TOOLS};
pub use prompt::PLAN_PROMPT_SECTION;
pub use propose::{Approval, PROPOSE_PLAN, PlanApproval, ProposePlan};
pub use state::PlanMode;
