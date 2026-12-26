//! The characters a default Windows console font draws: the table the glyph tests check the unicode tier against.
//!
//! Checked on 2026-12-18 against the cmap of Consolas (`C:\Windows\Fonts\consola.ttf`, the conhost default) and Cascadia
//! Mono (`CascadiaMono.ttf` of Windows Terminal 1.25.3131.0, its default). Every entry is in both fonts. Entries are the
//! complete blocks where both fonts have every code point (printable ASCII, Latin-1, box drawing) and single code points
//! where they do not: of the block elements, Consolas has only the half blocks, the full block and the shades, and
//! lacks the eighths and the quadrants. The table of the checks is in docs/engine/changes/2026-12-17-glyph-tiers-ui.md.

/// Inclusive ranges of code points that Consolas and Cascadia Mono both draw.
pub const CONSOLE_REPERTOIRE: &[(char, char)] = &[
    ('\u{20}', '\u{7E}'),
    ('\u{A0}', '\u{FF}'),
    ('\u{2013}', '\u{2014}'),
    ('\u{2022}', '\u{2022}'),
    ('\u{2026}', '\u{2026}'),
    ('\u{2190}', '\u{2195}'),
    ('\u{2500}', '\u{257F}'),
    ('\u{2580}', '\u{2580}'),
    ('\u{2584}', '\u{2584}'),
    ('\u{2588}', '\u{2588}'),
    ('\u{258C}', '\u{258C}'),
    ('\u{2590}', '\u{2590}'),
    ('\u{2591}', '\u{2593}'),
];

/// Whether `ch` is in [`CONSOLE_REPERTOIRE`].
#[must_use]
pub fn in_repertoire(ch: char) -> bool {
    CONSOLE_REPERTOIRE.iter().any(|&(lo, hi)| (lo..=hi).contains(&ch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_holds_the_glyphs_the_unicode_tier_uses() {
        for ch in "·•…——↑↓«»─│╭╰█▀▄▌▐░▒▓ ~!a9".chars() {
            assert!(in_repertoire(ch), "{ch:?}");
        }
    }

    #[test]
    fn the_table_leaves_out_the_symbols_no_default_font_has() {
        for ch in "◐○◑●⦿◷⟲↯⑂⌂⛁✦⚙⠋✓✗❯▖▘▝▗▙▟▁▔\u{F013E}\u{1FB00}\u{2800}🎟".chars()
        {
            assert!(!in_repertoire(ch), "{ch:?}");
        }
    }
}
