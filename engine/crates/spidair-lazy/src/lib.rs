//! Dormant tool bundles for the spidair engine (Node `extensions/lazy-tools`, dispatcher mode included).
//!
//! Dormant bundles (web, MCP, subagents, recall, image) stay out of the request. A user prompt that names a bundle
//! by a whole-word trigger phrase loads it for the session; the model can also load one with `enable_tools`, or find
//! single tools with `tool_search`. A loaded tool runs through `use_tool` (dispatcher mode), which checks the
//! arguments against the tool's JSON Schema, then the registry's [`CallGate`].
//!
//! This crate has no agent dependency. The agent integrates it like this:
//!
//! 1. At session start, build the registry once from the core tools and the bundles (`Bundle::standard(id, tools)`
//!    for the standard bundles), skipping it when [`Settings::enabled`] is off, and pass the [`CallGate`] of the
//!    agent's tool hook. Restore a resumed branch with [`Registry::restore`], passing the bundle ids and tool names
//!    of its `enable_tools` and `tool_search` results and its prompt notices (`details.bundle` / `details.loaded`).
//! 2. For each request, set the tools to `registry.declared_tools(native)`, where `native` is true for a model with
//!    native mid-conversation tool changes (then loaded tools are declared at once and `use_tool` is left out).
//! 3. At each user prompt, call `registry.on_prompt(text)`; a `Some(announcement)` is added to that turn (as a
//!    hidden custom message). In dispatcher mode the announcement says to call the tools through `use_tool`.
//! 4. After each compaction, call `registry.on_compaction()`: the loaded tools are then declared from the next request.
//!
//! The declared list only grows, in the order the tools were first declared, so the prompt cache prefix is stable. A
//! tool that reports itself unavailable ([`spidair_types::Tool::unavailable`]: no login, no browser) is dropped when the
//! registry is built, so it is never declared, announced or listed; a tool that reports it only when its bundle loads is
//! skipped then, and the result says why. A tool absent from the start stays absent, so a credential stored mid-session
//! reaches the model after a restart, not in the middle of a cached prefix.
//!
//! Two sets sit outside the bundles. The core tools ([`CORE_TOOLS`]: read, bash, edit, write) are declared from the
//! first request and load nothing — `is_core` is the check a caller uses before it hands a tool to a bundle. `ls`,
//! `grep` and `find` are folded into `bash` (Node offers no such tools), and `job` and every other engine tool ride a
//! dormant bundle. `tool_search` ranks the dormant tools with a [`ToolIndex`] the registry holds: [`Bm25Index`] by
//! default, BM25 over the tool name (weight 3), the parameter names (weight 2) and the description (weight 1),
//! computed offline and deterministically, so a vector backend can replace it through [`Registry::with_index`]
//! without a dependency here. Only a tool the query names well enough is loaded: [`Bm25Index::relative_cutoff`] and
//! [`Bm25Index::min_score`] drop the weak hits, and a search that leaves none answers with the nearest names instead.
//!
//! MCP servers register after startup: one server is one bundle, `Bundle::new(server_name, &[], tools)`, where the
//! tools are listed from a cache and each `execute` starts the server on its first call. Call
//! [`Registry::add_bundle`] when the server is known; the bundle loads by its name in a prompt or by `enable_tools`.
//!
//! ```no_run
//! use spidair_lazy::{Registry, Settings};
//!
//! let registry = Registry::new(Vec::new(), Vec::new(), None);
//! let declared = registry.declared_tools(false); // AgentConfig.tools for a dispatcher-mode model
//! let notice = registry.on_prompt("Search the web for the LTS version.");
//! # let _ = (declared, notice, Settings::default());
//! ```

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod alias;
mod dispatch;
mod registry;
mod search;
mod settings;
mod tools;
mod triggers;

pub use alias::engine_tool;
pub use dispatch::{ENABLE_TOOL, TOOL_SEARCH, USE_TOOL, announced, argument_problems};
pub use registry::{Bundle, CallGate, Registry};
pub use search::{Bm25Index, ToolIndex};
pub use settings::Settings;
pub use triggers::{
    ALWAYS_TOOLS, CORE_TOOLS, STANDARD_BUNDLES, StandardBundle, is_core, standard_bundle, tool_bundle_summary,
};
