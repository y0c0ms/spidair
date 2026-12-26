//! MCP client for the spidair engine. It reads the `mcp.json` server list and turns each server into a dormant
//! bundle: its tool definitions come from a cache file, and no server process starts until one of its tools is
//! called or a load has to list the tools. Remote tools are exposed as spidair tools named `mcp__<server>__<tool>`.
//!
//! The protocol and the stdio and streamable HTTP transports come from the `rmcp` SDK; this crate owns the config
//! reader, the cache, the bundles, the OAuth token store and login, and the tool wrapper.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod auth;
pub mod broker;
pub mod broker_client;
pub mod broker_proto;
pub mod bundle;
mod cache;
pub mod client;
pub mod config;
mod connection;
pub mod error;
mod platform;
pub mod tool;

pub use broker::{Allow, BrokerHandle};
pub use broker_client::{BrokerClient, broker_tools};
pub use error::McpError;
