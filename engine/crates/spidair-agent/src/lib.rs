//! The agent loop: turns, tool calls, background tool calls, steering, abort, events.
//!
//! An [`Agent`] owns a conversation and runs Pi's agent loop (`pi-agent-core` `agent-loop.ts`) on the tokio
//! runtime: each turn sends the conversation (through the optional [`ContextHook`] and
//! [`spidair_types::convert_to_llm`]) to the [`spidair_types::Provider`], streams the response, runs the tool calls
//! of the response in parallel (results in call order) and loops while the model asks for tools. Everything is
//! reported as [`spidair_types::AgentEvent`]s to every subscriber.
//!
//! Background tool calls (LEAN-CORE.md): a tool that returns [`spidair_types::ToolOutcome::Pending`] ends its call
//! at once with the job's receipt; when the job finishes its result is delivered as a `custom` message
//! (`customType: "job_result"`) at the next batch boundary, or starts a new run when the agent is idle. The
//! built-in `job` tool lets the model wait for, check or cancel a job; open jobs are listed in the system prompt
//! of every request.
//!
//! All methods that start work (`prompt`, `steer`, `follow_up`) must be called inside a tokio runtime.
//!
//! ```no_run
//! # async fn demo(provider: std::sync::Arc<dyn spidair_types::Provider>, model: spidair_types::Model) {
//! use spidair_agent::{Agent, AgentConfig};
//! let agent = Agent::new(AgentConfig::new(provider, model));
//! let mut events = agent.subscribe();
//! agent.prompt(spidair_types::UserMessage::new("hello")).await;
//! while let Ok(event) = events.try_recv() {
//!     println!("{}", serde_json::to_string(&event).unwrap_or_default());
//! }
//! # }
//! ```

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod agent;
mod compaction;
mod config;
mod effort;
mod events;
mod heal;
mod hook;
mod jobs;
mod lazy;
mod level_gate;
mod sanitize;
mod turn;
mod usage_limit;
mod usage_wait;

pub use agent::{Agent, Held, RequestBarrier};
pub use compaction::{CompactOutcome, Compaction, context_tokens};
pub use config::{AgentConfig, ContextHook, JobDelivered, Notifier};
pub use effort::fixed_request_thinking;
pub use events::{AgentEvents, TryRecvError};
pub use hook::{HookChain, LifecycleHook, ToolHook};
pub use jobs::{JOB_RESULT_TYPE, JOB_TOOL_NAME, JobInfo, JobStatus, job_tool, recovered_result};
pub use lazy::{LAZY_TOOLS_TYPE, declares_mid_conversation};
pub use turn::gate_then_before;
pub use usage_limit::{ResumeSource, UsageWindow};
pub use usage_wait::{PendingResume, UsageSource};
