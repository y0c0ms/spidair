//! The text helpers live in the spidair-text crate; this module keeps their `text::` paths.

pub use spidair_text::{ansi_line, clip, fit_hint, truncate, width, wrap};
// Crate-internal in spidair-tui: `pub` in spidair-text only so this crate can use them.
pub(crate) use spidair_text::{hard_wrap, prefix_within, slice_or_empty, suffix_within};

/// Pasted `text` for a one-line field: the line ends at its end are dropped, any other line end (a terminal sends a carriage
/// return) and a tab is a space, and control characters are dropped.
pub(crate) fn one_line(text: &str) -> String {
    text.trim_end_matches(['\n', '\r'])
        .replace("\r\n", " ")
        .replace(['\n', '\r', '\t'], " ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}
