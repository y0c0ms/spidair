//! The `todo` tool: a task list the agent keeps for multi-step work, shown above the prompt while items are open.
//!
//! Port of the Node extension `extensions/todo`. [`list`] holds the model and the update rules, [`store`] the shared
//! state and its restore from the session, [`tool`] the [`spidair_types::Tool`]. Like Node, the list after each call
//! travels in the tool result's `details` (`{"state": ..., "action": ...}`), so the session keeps it with no extra
//! entry: a resume rebuilds the store from the `todo` results on the active path ([`rebuild`], last one wins).

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

pub mod list;
pub mod reminders;
pub mod store;
pub mod tool;

pub use list::{Action, NewItem, TodoItem, TodoParams, TodoState, TodoStatus, list_text};
pub use reminders::{
    Change, FileError, REMINDERS_FILE, REMINDERS_TOOL, Refused, Reminder, Reminders, RemindersFile, RemindersTool,
};
pub use store::{TodoStore, rebuild};
pub use tool::{TOOL_NAME, TodoTool};
