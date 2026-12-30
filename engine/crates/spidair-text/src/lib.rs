//! The TUI's text helpers, in their own crate so that an edit to them rebuilds and mutation-tests on their own.
//! The rules (display width, ANSI text to styled spans, truncation, word wrap) are documented in `text.rs`.

#![warn(clippy::string_slice)] // a byte slice of text can split a character: see the lint, and fix or justify each site

mod text;

pub use text::{ansi_line, clip, hard_wrap, prefix_within, slice_or_empty, suffix_within, truncate, width, wrap};
