//! Hostile text for property tests: the characters that broke the operator's startup (a `»` before a command name, an emoji
//! with a variation selector in a session title) and the ones the cutting and measuring code is most likely to get wrong.
//!
//! [`hostile_text`] draws a short string of those pieces, and [`cases`] reads the case count (64 by default,
//! `PROPTEST_CASES` raises it).

use proptest::prelude::*;

/// The pieces a hostile string is built from. Each is valid UTF-8 and at most a few cells wide.
const PIECES: &[&str] = &[
    "a",
    "Z",
    " ",
    "\t",
    "\n",
    "\r",
    "/",
    "/rename",
    "»",
    "«",
    "é",
    "e\u{301}",
    "\u{301}",
    "\u{200D}",
    "👩\u{200D}💻",
    "👨\u{200D}👩\u{200D}👧",
    "👍",
    "👍\u{FE0F}",
    "☺\u{FE0E}",
    "🎟\u{FE0F}",
    "🧑\u{1F3FD}",
    "中文",
    "ｆｕｌｌ",
    "\u{200F}",
    "\u{202E}",
    "\u{7}",
    "\u{1b}[31m",
    "·",
    "─",
    "█",
];

/// Hostile text: a few pieces from [`PIECES`], an arbitrary character, or a very long word.
pub fn hostile_text() -> BoxedStrategy<String> {
    let piece = prop_oneof![
        8 => proptest::sample::select(PIECES).prop_map(str::to_owned),
        1 => any::<char>().prop_map(String::from),
        1 => (1usize..=240).prop_map(|n| "wordy".repeat(n.div_ceil(5)).chars().take(n).collect()),
    ];
    prop::collection::vec(piece, 0..12)
        .prop_map(|parts| parts.concat())
        .boxed()
}

/// The property case count: `PROPTEST_CASES` when it is set to a number, else 64.
pub fn cases() -> ProptestConfig {
    let n = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64);
    ProptestConfig::with_cases(n)
}

/// A char boundary of `text` for a random `pick`: the boundary at or before byte `pick % (len + 1)`. Cursors and cut
/// points come from here, so a test never asks for a split inside a character.
pub fn boundary(text: &str, pick: usize) -> usize {
    let mut at = pick % (text.len() + 1);
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}
