//! The text helpers live in the spidair-text crate; this module keeps their `text::` paths.

pub use spidair_text::{ansi_line, clip, truncate, width, wrap};
// Crate-internal in spidair-tui: `pub` in spidair-text only so this crate can use them.
pub(crate) use spidair_text::{hard_wrap, prefix_within, slice_or_empty, suffix_within};
