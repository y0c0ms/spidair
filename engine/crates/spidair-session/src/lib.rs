//! Pi-compatible JSONL session tree with a side index for fast resume.
//!
//! A session file is Pi's format (`pi-coding-agent` `session-manager`): a `session` header line, then one JSON
//! entry per line, each with an `id` and a `parentId`, forming a tree. The leaf is the last entry written (or the
//! one [`Session::branch`] moved to); the active path runs from the root to the leaf, and
//! [`Session::build_context`] turns it into the messages the agent resumes with, honouring compactions, branch
//! summaries and context edits exactly like Pi. Files written here open in Pi and the other way round; entries
//! of unknown types are kept and passed through.
//!
//! One deliberate divergence from Pi: a legacy `model_change {"model": "prov/id"}` resumes with the model split
//! into provider and modelId (Pi gives `model: {}`); see [`ModelChangeEntry`].
//!
//! Opening streams the file once and keeps only a light index per entry (offset, parent, what it changes); entry
//! bodies are read when needed. For large files the index is saved next to the session as `<file>.idx`, so the
//! next open reads only that and the lines appended since.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod branch;
mod cache_retention;
mod context;
mod entry;
mod inbox;
mod index;
mod lock;
mod migrate;
mod name;
mod older;
mod outline;
mod saver;
mod session;
mod session_id;
mod stats;
mod swarm;
mod tree;
mod voice_entry;

pub use context::{AfterReply, Context, ModelRef, messages_of_path};
pub use entry::{
    BranchSummaryEntry, CURRENT_VERSION, CompactionEntry, ContextEditEntry, CustomEntry, CustomMessageEntry, Entry,
    InboxEntry, MessageEntry, ModelChangeEntry, RepairEntry, SessionHeader, SessionInfoEntry, ThinkingLevelChangeEntry,
};
pub use inbox::{
    ANSWER_TOOL, ASK_HANDLE_DETAIL, ASK_TOOL, ASK_USER_TOOL, CLOSED_CHAT, CLOSED_DISMISSED, CLOSED_OLD,
    CLOSED_RUN_ENDED, CLOSED_WENT_ON, ChatReply, InboxCounts, InboxItem, ItemKind, PROGRESS_TOOL, Progress, Question,
    RunRef, Speaker, Thread, ThreadLine, ask_handle, unread_counts,
};
pub use lock::{Claim, claim, remove_lock_file};
pub use older::OlderEntries;
pub use saver::{
    EventSource, Identity, SaveNotice, SaveWatch, Saver, SaverHandle, SharedSession, save_event, save_history,
};
pub use session::{
    DETACHED_MESSAGE, LoadObserver, NewCompaction, OPEN_ELSEWHERE_MESSAGE, PathReader, Session, SessionInfo,
    check_opens, default_session_dir, entries_loaded_on_this_thread, replace_session_file, with_load_progress,
    write_new_file,
};
pub use session_id::new_session_id;
pub use stats::SessionStats;
pub use tree::UserEntry;
pub use voice_entry::{VOICE_MARKER, is_spoken, spoken_prompt};
