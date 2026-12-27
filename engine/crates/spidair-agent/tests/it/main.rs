//! Integration tests of the `spidair-agent` crate, one binary (`cargo nextest run -p spidair-agent`): each former
//! `tests/<name>.rs` is module `<name>`, shared helpers are declared once here.

mod common;

mod after_batch;
mod agent;
mod cache_common;
mod cache_gate;
mod cache_replay;
mod compaction;
mod heal_scope;
mod heal_steps;
mod hook;
mod hook_inputs;
mod lazy;
mod lifecycle;
mod overflow_retry;
mod provider_overflow;
mod queue;
mod queue_log;
mod refused_prompt;
mod request_wait;
mod settle;
mod standing;
mod stop_after_turn;
mod thinking_level;
mod usage_wait;
mod verify_mutants;
