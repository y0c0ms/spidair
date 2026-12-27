//! Integration tests of `serve()`: Pi's RPC commands over JSONL, against a real agent on the mock Anthropic server
//! (or a provider that stays open until aborted). One module per concern; `harness` holds the shared fixtures.

#![expect(clippy::expect_used, reason = "test fixtures fail the test loudly")]

mod ask;
mod compact;
mod harness;
mod models;
mod prompt;
mod protocol;
mod session_commands;
mod set_model;
mod state;
mod unsupported;
mod usage;
