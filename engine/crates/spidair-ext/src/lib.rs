//! Extension API and registry for the spidair engine.
//!
//! Extensions are native Rust values that receive host events and return decisions. This crate holds the event
//! names and payloads, the UI state they can read, and the registry that dispatches to them.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

/// The host API version that a manifest's `api` semver requirement is checked against.
///
/// A breaking change to `Extension`, `HostEvent`, `Effect` or `Cx` is a major bump; an additive change is a minor bump.
/// 1.1.0 adds the model-facing half of the API: `Extension::tools`, `Extension::call_tool`, the `ToolCall` it runs with,
/// `Extension::set_todo_list` and `Extension::tick`.
pub const API_VERSION: &str = "1.1.0";

pub mod effect;
pub mod event;
pub mod flags;
pub mod gates;
pub mod input;
pub mod markdown;
pub mod registry;
pub mod ui_state;
