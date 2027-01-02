//! Terminal UI of the spidair engine.
//!
//! Every visible part (transcript, editor, dialogs, footer, widgets) implements [`Component`]: it reports its
//! height for a width and renders into a ratatui [`ratatui::buffer::Buffer`] with the active [`Theme`]. The app shell
//! ([`app`]) stacks the components with a ratatui layout and drives them from terminal input, the agent's
//! [`spidair_types::AgentEvent`]s and an animation tick. [`source`] feeds the UI without an agent (a scripted demo
//! run, or a replayed Pi session), for development and tests.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]
#![warn(clippy::string_slice)] // a byte slice of text can split a character: see the lint, and fix or justify each site

pub mod app;
pub mod clipboard;
pub mod clipboard_image;
pub mod clipboard_paste;
pub mod commands;
mod component;
pub mod dialog;
pub mod editor;
pub mod external_editor;
pub mod find;
pub mod footer;
mod git_child;
pub mod git_status;
mod highlight;
pub mod keyboard;
pub mod keys;
pub mod markdown;
pub mod mention;
pub mod overlay;
pub mod panel;
pub mod paste_file;
pub mod prompt_frame;
pub mod run_panel;
pub mod scrollbar;
pub mod settings;
pub mod source;
pub mod tex_build;
pub mod text;
pub mod todo_widget;
pub mod transcript;
pub mod voice;
pub mod widgets;

pub use component::{Component, Handled};
pub use panel::changes_local::EditBaselines;
/// The boot animation, now in the `spidair-boot` crate (re-exported under its old path).
pub use spidair_boot as boot;
/// The theme, now in the `spidair-theme` crate (re-exported under its old path).
pub use spidair_theme as theme;
pub use theme::{Theme, Token};
