//! The Git tab of the side panel, at its place in the strip (`alt+4`, after Files).
//!
//! The tab itself is [`crate::panel::git::GitView`]: its state, keys and drawing live in `panel/git`, its reads in
//! `panel/git/status.rs` and `panel/git/branches.rs`, its writes — the operator's own keypresses, never the agent's —
//! in `panel/git/act.rs`, and its two boxes (commit, push/pull) in `overlay/git_commit.rs`. This module is the side
//! panel's name for the view, so the tab's place in the strip and everything the app calls (`GitView::new`,
//! `set_sources`, `refresh`, `tick`, `next_deadline`, `count`) reads as it did before the view was filled in.
//!
//! The app feeds it the session's folder ([`GitView::set_sources`]), refreshes it when the tab is shown, after a bash call
//! and after each of the view's own actions, and ticks it with the `shown` flag that gates the 2 s poll.

pub use crate::panel::git::GitView;
