//! Per-turn file checkpoints: the content of every file the agent edits is kept before its first edit in a turn, so
//! `/rewind` can put the files back. A content store, not a git shadow ref: it works in a git repo and in a plain
//! directory, and it never touches the user's index, branches, refs or objects.
//!
//! Layout under the session's directory: `checkpoints/turns/<id>.json` (one manifest per turn) and
//! `checkpoints/blobs/<sha256>` (the file contents). Only `edit` and `write` calls are tracked (see [`CheckpointHook`]):
//! edits made by `bash` are not.
//!
//! Ported from oh-my-pi (MIT, packages/coding-agent/src/tools/checkpoint.ts at v18.20.0). Copyright (c) 2025 Mario
//! Zechner (oh-my-pi contributors). The behaviour is ported, not the code: the store is content-addressed, not git.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod blob;
mod error;
mod hook;
mod store;

use std::path::Path;
use std::sync::{Arc, Mutex};

use spidair_agent::ToolHook;

pub use error::{Error, Result};
pub use hook::CheckpointHook;
pub use store::{Checkpoints, KEEP_TURNS, RestoreReport, TurnInfo};

/// The store shared by the tool hook (which snapshots) and `/rewind` (which lists, diffs and restores).
pub type SharedCheckpoints = Arc<Mutex<Checkpoints>>;

/// Opens (or creates) the store under `session_dir` for the workspace `cwd`.
pub fn open(session_dir: &Path, cwd: &Path) -> Result<SharedCheckpoints> {
    Ok(Arc::new(Mutex::new(Checkpoints::open(session_dir, cwd)?)))
}

/// The tool hook for `shared`: snapshots the files `edit` and `write` are about to change.
pub fn hook(shared: &SharedCheckpoints) -> Arc<dyn ToolHook> {
    Arc::new(CheckpointHook::new(shared.clone()))
}
