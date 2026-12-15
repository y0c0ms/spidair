//! Workspace brief: a `<workspace>` block with the file tree and small files of the working directory, appended once
//! to the first user message of a session. Reads only under the working directory; secret-looking paths and
//! binary files are never included.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]

mod block;
mod secret;
mod settings;
mod tree;
mod walk;

pub use block::{add_brief, build_block};
pub use settings::{brief_enabled, brief_enabled_for_print};
