//! Integration tests of the `spidair-mcp` crate, one binary (`cargo nextest run -p spidair-mcp`): each former
//! `tests/<name>.rs` is module `<name>`. The fake stdio server is the crate's `spidair-mcp-fake-server` bin (`tests/it/bin`).
#![cfg_attr(
    not(unix),
    allow(
        dead_code,
        unused_imports,
        reason = "the lazy tests are unix-only (file modes, shell wrappers), so some helpers and imports are unused off unix"
    )
)]

mod auth;
mod broker;
mod broker_proto;
mod client;
mod lazy;
mod live;
mod tool;
