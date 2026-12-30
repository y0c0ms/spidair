//! Native subagents for spidair: agent definitions from markdown files, the `subagent` tool, async runs whose results
//! arrive as background tool results, the run tree shown in the TUI, optional git worktrees per child and the spawn
//! budget. Children are separate `spidair` processes speaking Pi's RPC JSON-lines protocol over stdin/stdout.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod agents;
pub mod builtin;
pub mod child;
pub mod discovery;
mod job_progress;
pub mod model;
mod platform;
pub mod prune;
pub mod runner;
pub mod settings;
pub mod swarm;
pub mod swarm_status;
pub mod tool;
pub mod tree;
pub mod worktree;

pub use model::*;
