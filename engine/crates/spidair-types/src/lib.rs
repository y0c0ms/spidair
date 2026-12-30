//! Shared types of the spidair engine: messages, content blocks, usage, models, ids, errors, streaming and agent
//! events, and the two contracts other crates implement ([`Provider`] and [`Tool`]).
//!
//! Messages serialise to the same JSON as Pi (`@earendil-works/pi-ai`, `pi-agent-core`, `pi-coding-agent`), so
//! Pi sessions read and write back unchanged; unknown roles, block types and fields are kept, not rejected.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod canonical;
mod content;
mod env_vars;
mod error;
mod event;
mod exe;
pub mod home;
pub mod ids;
mod log_file;
mod log_hook;
mod message;
mod model;
#[cfg(test)]
mod own_process;
pub mod path;
mod path_dirs;
mod provider;
mod repair;
mod replace;
pub mod settings_file;
mod startup_notice;
pub mod startup_steps;
mod startup_trace;
mod stream;
mod surrogates;
mod tool;
mod usage;
mod voice;
mod wait;

pub use canonical::canonical_path;
pub use content::{ContentBlock, ImageContent, TextContent, ThinkingContent, ToolCall, blocks_text, without_nulls};
pub use env_vars::utf8_env;
pub use error::{Error, Result};
pub use event::{AgentEvent, run_aborted};
pub use exe::self_exe;
pub use log_file::append_log_line;
pub use log_hook::{log_line, set_log_hook};
pub use message::{
    AssistantMessage, BRANCH_SUMMARY_PREFIX, BRANCH_SUMMARY_SUFFIX, BashExecutionMessage, BranchSummaryMessage,
    COMPACTION_SUMMARY_PREFIX, COMPACTION_SUMMARY_SUFFIX, CompactionSummaryMessage, CustomMessage, Extra,
    IMPORTED_FROM, Message, SystemMessage, ToolResultMessage, UserContent, UserMessage, convert_to_llm,
};
pub use model::{
    CostTier, DEFAULT_CONTEXT_WINDOW, DEFAULT_MAX_TOKENS, InputModality, Model, ModelCost, ModelDefinition,
    ModelsConfig, ProviderConfig, Secret, SubagentModel, ThinkingLevel, reference_names, subagent_capable,
    subagent_may_run, supported_thinking_levels,
};
pub use path_dirs::{path_dirs, path_dirs_of};
pub use provider::{CancelToken, Provider, StreamRequest, ToolAnchor, ToolLoad, ToolLoads};
pub use repair::{
    LOCAL_SUMMARY, NOTE_MARK, REFUSAL_KEY, REFUSED_PROMPT_KEY, Refusal, RepairSpec, block_of, is_content_refusal,
    is_note, note, replace_block,
};
pub use replace::{WriteLock, create_like, lock_for_write, open_shared, replace_file, temp_beside, try_lock_for_write};
pub use startup_notice::{startup_notice, take_startup_notices};
pub use startup_trace::{mark as startup_mark, mark_first as startup_mark_first, watch as watch_startup_marks};
pub use stream::{AssistantAccumulator, AssistantEvent};
pub use surrogates::mend_surrogates;
pub use tool::{
    Arrival, BoxFuture, ConstrainedSampling, Job, JobCompleter, JobProgress, Preempt, StrictMode, Tool, ToolContext,
    ToolDef, ToolOutcome, ToolOutput, ToolUpdates,
};
pub use usage::{Cost, StopReason, Usage};
pub use voice::{
    VOICE_NOTE, VOICE_NOTE_ANEW, VOICE_OFF_NOTE, VOICE_TAG, is_spoken, voice_note_due, voice_off_due,
    without_voice_note, without_voice_notes,
};
pub use wait::{LONGEST_WAIT_HOURS, RequestWait, WAIT_TOO_LONG_KEY, WaitReason};
