//! Model discovery, the models.dev catalog source and llama-swap provider registration (see docs/engine/EXT-TRIAGE.md,
//! usage/model-panels CORE split).

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod discovery;
pub mod favorites;
pub mod llama_swap;
pub mod models_dev;
