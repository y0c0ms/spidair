//! The Files tab's browser: [`walk`] reads one folder and windows a long list, [`search`] looks inside the files of
//! the folder for the search bar's `contents` chip, and [`render`] draws what the view shows. The view itself is [`crate::panel::side::files`], which owns the
//! path bar, the history, the marks of the session's changes and the threads these two run on.
//!
//! Neither module touches the UI thread: a folder read and a name filter come back over a channel the view drains,
//! and a contents search streams its matches the same way (the `rg` child when ripgrep is on `PATH`, else the
//! in-process `ignore` + `grep-searcher` pair).

pub mod bars;
pub mod fuzzy;
pub mod icons;
pub mod index;
pub mod render;
pub mod search;
pub mod walk;
