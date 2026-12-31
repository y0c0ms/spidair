//! The TUI's text helpers, in their own crate so that an edit to them rebuilds and mutation-tests on their own.
//! The rules (display width, ANSI text to styled spans, truncation, word wrap) are documented in `text.rs`.

#![cfg_attr(not(test), deny(clippy::print_stderr, clippy::print_stdout))]
#![warn(clippy::string_slice)] // a byte slice of text can split a character: see the lint, and fix or justify each site

mod text;

pub use text::{
    ansi_line, clip, fit_hint, hard_wrap, prefix_within, slice_or_empty, suffix_within, truncate, width, wrap,
};
