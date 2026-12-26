//! Headless JSONL RPC mode for spidair: commands on stdin, responses and events on stdout, one JSON object per line,
//! following Pi's RPC protocol (`--mode rpc`) so existing clients (the subagent runner, editors) work unchanged.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod events;
pub mod notice;
pub mod protocol;
pub mod server;

pub use notice::system_notice;
pub use server::{
    Host, Prepared, Refresh, ServeInfo, checked_thinking, fixed_effort_refusal, off_refusal, sent_level, serve,
    set_thinking, set_thinking_unless_fixed, supported_thinking_levels, switch_model,
};
