//! Shell hooks: Claude Code's `hooks` settings bridged to the agent's tool and lifecycle hooks.
//!
//! [`HooksConfig`] is the value of the `hooks` settings key, in Claude Code's shape. [`ShellHooks`] implements
//! [`spidair_agent::ToolHook`] and [`spidair_agent::LifecycleHook`] and runs the configured commands:
//!
//! | event | fires at | blocks / effects |
//! |---|---|---|
//! | `PreToolUse` | before a tool call runs | deny (exit 2, `decision: block`, `permissionDecision: deny`) refuses the call |
//! | `PostToolUse` | after a tool result (also partial updates) | `block` appends the reason; `additionalContext` appends text |
//! | `UserPromptSubmit` | a user prompt is submitted | `block` refuses the prompt; `additionalContext` is reported (not yet delivered) |
//! | `Stop` | a turn without tool calls | reported only: the run cannot continue from it yet |
//! | `SessionStart` / `SessionEnd` | [`ShellHooks::fire_session_start`] / `session_end` | output not used |
//! | `Notification` | [`ShellHooks::fire_notification`] (the app layer sends its notices) | output not used |
//!
//! Protocol (per command, `sh -c` or the Windows shell, cwd = the agent's): stdin is one JSON object with Claude's field names
//! (`session_id`, `transcript_path` = `""`, `cwd`, `hook_event_name`, plus `tool_name`/`tool_input` for tool
//! events, `tool_response` for `PostToolUse`, `prompt` for `UserPromptSubmit`, `stop_hook_active` = false for
//! `Stop`). Exit 0 with a JSON object on stdout reads `continue`, `stopReason`, `decision`, `reason` and
//! `hookSpecificOutput` (`permissionDecision`, `permissionDecisionReason`, `additionalContext`). Exit 2 blocks, with
//! stderr as the reason.
//!
//! A refusal always holds: a `block`, `deny`, `ask` or `continue: false` that was read counts whatever the exit code, a timeout or
//! a program the hook left running. When the answer cannot be read (a timeout, a signal, a command that does not start, output
//! that is still held open, longer than 64 KiB, broken JSON, an unknown decision), `PreToolUse` and `UserPromptSubmit` refuse and
//! the problem goes to the notifier. Any other end (another exit code, text that is no JSON) is the hook's own error: it goes
//! to the notifier and the turn goes on.
//!
//! Differences from Claude Code, all deliberate for this round:
//! - matchers: `""` or `"*"` match every tool; otherwise `|`-separated exact tool names (Claude takes a regex);
//! - `timeout` is in seconds, default 30, at least 1 (Claude's default is 60), and a hook that runs into it refuses (Claude
//!   goes on);
//! - `permissionDecision: "ask"` is a deny with the reason (there is no user to ask in headless mode);
//! - `updatedInput` (rewriting tool arguments) is not supported: the tool hook has no argument rewrite yet;
//! - `PostToolUse` `tool_input` is the input of the same call, kept for the latest 1024 calls (an older background job gets `null`);
//! - `continue: false` ends the run before its next request (through the error path), at a tool or prompt event;
//! - a hook process is bounded by its timeout, output is kept to 64 KiB per stream, and stdin never blocks a turn.
//!
//! Hooks run synchronously on the calling thread (the tool hook trait is sync): a slow hook delays the turn by at
//! most its timeout.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod config;
mod platform;
mod process;
mod reply;
mod shell;

pub use config::{Group, HookCommand, HooksConfig};
pub use shell::{Notifier, ShellHooks};
