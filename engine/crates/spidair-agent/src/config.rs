//! What an agent runs with: provider, model, prompt, tools, and the context hook.

use std::path::PathBuf;
use std::sync::Arc;

use spidair_types::{BoxFuture, CancelToken, Message, Model, Provider, Result, ThinkingLevel, Tool, ToolLoads};

use crate::compaction::Compaction;
use crate::hook::{LifecycleHook, ToolHook};
use crate::usage_wait::UsageSource;

/// Rewrites the conversation before each model request (Pi's `transformContext`), e.g. for compaction or
/// context pruning. The result is sent, not stored: the agent's messages stay unchanged.
pub trait ContextHook: Send + Sync {
    /// Returns the messages to send instead of `messages`. An `Err` ends the run with an assistant error message.
    fn transform(&self, messages: Vec<Message>, cancel: CancelToken) -> BoxFuture<'_, Result<Vec<Message>>>;
}

/// Shows a notice the user should see (a dim status line on the TUI) and that the agent cannot return to a caller. The
/// host sets it; the text is also logged.
pub type Notifier = Arc<dyn Fn(&str) + Send + Sync>;

/// Told the id of a background job whose result has reached the conversation: its `job_result` message was added to it,
/// or a `job` call returned it. Called outside the agent's lock by the turn loop; a `job` call calls it under the lock, so
/// it must not call the agent (see [`crate::Agent::set_job_delivered`]).
pub type JobDelivered = Arc<dyn Fn(&str) + Send + Sync>;

/// Configuration of an [`crate::Agent`]; every field can be changed later through the agent's setters.
#[derive(Clone)]
pub struct AgentConfig {
    /// The model API.
    pub provider: Arc<dyn Provider>,
    /// The model to call.
    pub model: Model,
    /// System prompt.
    pub system_prompt: String,
    /// Tools the model may call (the built-in `job` tool is added).
    pub tools: Vec<Arc<dyn Tool>>,
    /// Reasoning effort.
    pub thinking: ThinkingLevel,
    /// Working directory given to tools.
    pub cwd: PathBuf,
    /// Session id, sent to the provider for prompt caching.
    pub session_id: Option<String>,
    /// Output token limit (default: the model's).
    pub max_tokens: Option<u64>,
    /// Rewrites the conversation before each request.
    pub context_hook: Option<Arc<dyn ContextHook>>,
    /// Offer the built-in `job` tool; when false it is neither in the requests nor callable.
    pub job_tool: bool,
    /// Checks tool calls before they run and rewrites their results and job results.
    pub tool_hook: Option<Arc<dyn ToolHook>>,
    /// Watches prompts, turns and sessions, in order (see [`LifecycleHook`]).
    pub lifecycle_hooks: Vec<Arc<dyn LifecycleHook>>,
    /// Compacts the conversation: automatically when a run finishes over the model's threshold, or on demand.
    pub compaction: Option<Arc<dyn Compaction>>,
    /// A usage limit that ends a run waits for the reset and resumes it (on by default; see
    /// [`Agent::set_usage_wait_enabled`](crate::Agent::set_usage_wait_enabled)).
    pub usage_wait: bool,
    /// The longest time one model request may wait, inside the run, for a usage window to reset or for a refusal (403)
    /// to pass; the same request is then sent again (see [`spidair_types::StreamRequest::longest_wait`]). `None` (the
    /// default here; the host sets it from `retry` in settings.json): a request does not wait.
    pub longest_wait: Option<std::time::Duration>,
    /// Looks up the usage windows the wait reads the reset from; `None`: the reset comes from the error text or a
    /// probe.
    pub usage_source: Option<Arc<dyn UsageSource>>,
    /// Dormant tool bundles (spidair-lazy): their loaded tools are declared and callable, a prompt that names a
    /// bundle loads it, and compaction resets the declaration (see [`crate::lazy`]). `None`: no dormant tools.
    pub lazy_tools: Option<spidair_lazy::Registry>,
    /// The mid-conversation tool changes of a resumed session's earlier processes, sent with every request: the provider
    /// uses them for the session's first request of this process and ignores them after (see [`ToolLoads`]).
    pub tool_loads: Option<ToolLoads>,
    /// How long a tool call that went to the background is still awaited before its receipt is returned: a job
    /// that ends within it (a search that fails at once, a two-command browser script) is answered as a normal tool
    /// result, with no job and no later delivery. Zero (the default): every job returns its receipt at once.
    pub job_grace: std::time::Duration,
    /// Shows the notices the user should see: a prompt a hook refused, an automatic compaction that failed. `None`: they
    /// are logged only.
    pub notify: Option<Notifier>,
    /// Told each background job whose result reached the conversation (see [`JobDelivered`]); `None`: nobody is told.
    pub job_delivered: Option<JobDelivered>,
    /// Whether the conversation is saved. One that is not cannot be resumed once left, and no notice says it can.
    pub saved: bool,
}

impl AgentConfig {
    /// A configuration for `model` on `provider`: empty prompt, no tools, thinking off, cwd `.`.
    pub fn new(provider: Arc<dyn Provider>, model: Model) -> Self {
        Self {
            provider,
            model,
            system_prompt: String::new(),
            tools: Vec::new(),
            thinking: ThinkingLevel::Off,
            cwd: PathBuf::from("."),
            session_id: None,
            max_tokens: None,
            context_hook: None,
            job_tool: true,
            tool_hook: None,
            lifecycle_hooks: Vec::new(),
            compaction: None,
            usage_wait: true,
            longest_wait: None,
            usage_source: None,
            lazy_tools: None,
            tool_loads: None,
            job_grace: std::time::Duration::ZERO,
            notify: None,
            job_delivered: None,
            saved: true,
        }
    }
}
