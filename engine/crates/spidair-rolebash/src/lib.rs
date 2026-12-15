//! Role bash policy for the spidair engine: the pure decision of which bash command line a restricted child role
//! (lead, manager) may run, ported from the Node `role-bash` extension.
//!
//! The `ToolHook` gate ([`RoleBashGate`]) is here too: it refuses a restricted role's bash calls before the approval
//! prompt. The wiring of the gate into the agent's chain is in the spidair crate.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod gate;
pub mod policy;

pub use gate::RoleBashGate;
pub use policy::{
    RESTRICTED_ROLES, Redirect, Refusal, Segment, Verdict, Word, decide_bash, is_restricted_role, lex, refusal_message,
    role_of,
};
