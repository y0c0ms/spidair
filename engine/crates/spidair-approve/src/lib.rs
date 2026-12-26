//! Tool approval modes: which tool calls run without asking, which ask the user, and which grants the session keeps.
//!
//! - [`Mode`]: `ask`, `cached`, `write`, `yolo` (`FromStr`, `Display`, `as_str`). Grants are consulted in `cached` and
//!   `write`.
//! - [`classify`] ([`Risk`]): read, edit (`edit`, `write`), shell (`bash`, with the read-only check of [`is_read_only`]),
//!   or other. Shell is read-only only when every simple command is on a short allowlist and nothing redirects,
//!   substitutes or wraps (`sudo`, `xargs`, `env`); when unsure it is not.
//! - [`decide`](fn@decide) and [`Decision`]: allow, ask ([`AskRequest`]), or refuse ([`no_bridge`] gives the refusal text for
//!   nobody-to-ask). Keys and grants are described in [`decide`](mod@decide)'s module ([`Key`], [`Grants`]).
//! - [`Approver`]: the session's mode and grants, with [`Approver::check`] that waits for an [`AskBridge`] answer.
//!   `AllowSession` stores the key; a refusal is never stored. A change to the agent's own model and config files (its
//!   `models.json`, `models-store.json`, `settings.json`, `auth.json`: rule `config.models-write`) asks in every mode, and
//!   [`Approver::confirm`] asks about a question the host builds (a subagent on an unmarked model).
//!
//! This crate has no UI and no tool execution: the engine's hook calls [`Approver::check`] for each call, after the
//! command guard and before the tool runs.
//!
//! Ported from oh-my-pi (MIT, packages/coding-agent/src/tools/approval.ts at v18.20.0; the behaviour, not the code).
//! Copyright (c) 2025 Mario Zechner (oh-my-pi contributors).

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod bash;
mod config;
mod decide;
mod detail;
mod gate;
mod mode;
mod risk;
pub mod voice;

pub use bash::is_read_only;
pub use decide::{Answer, AskRequest, Decision, Grants, Key, decide, key, no_bridge};
pub use gate::{Approver, AskBridge};
pub use mode::{Mode, UnknownMode};
pub use risk::{Risk, classify};
