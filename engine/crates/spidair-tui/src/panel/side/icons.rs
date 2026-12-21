//! The icons of the side panel's views: one single-colour line glyph per [`ViewIcon`], in the three [`IconMode`]s.
//!
//! Nerd Font glyphs ([`IconMode::Nerd`]) are the default look; the unicode set uses plain single-cell symbols that
//! no terminal draws as colour emoji; ascii is for fonts without either. Every glyph is one cell wide; the ascii
//! button (`>>`, `<<`) is two.

use unicode_width::UnicodeWidthStr;

use crate::prompt_frame::icons::IconMode;

/// The icon of one side-panel view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewIcon {
    /// Subagent runs (the default view).
    Agents,
    /// Diagrams and images.
    Diagram,
    /// The agent's browser page.
    Browser,
    /// Files changed in the session.
    Files,
    /// Todo list (extension example).
    Todo,
    /// Test runs (extension).
    Tests,
    /// Git log and diff (extension).
    Git,
    /// The operator's notes (`<cwd>/.spidair/notes/`, one file per note).
    Notes,
    /// Quota windows and cost (extension).
    Usage,
    /// Job and tool output (extension).
    Logs,
    /// Everything running in the session: background jobs and subagent runs (the Jobs tab).
    Jobs,
    /// The cards of the repository by state, and the session's open questions (the Board tab).
    Board,
    /// Health of a set of servers, such as a cluster's nodes and alerts (an extension tab).
    Server,
    /// The settings of the harness and of the session (the Settings tab, always the last one).
    Settings,
}

/// The glyph of `icon` in `mode`: one cell wide, no emoji. Nerd draws the icon. Unicode and ascii draw the view's
/// initial ([`initial`]), since a font without the Nerd symbols shows the view's name beside it (see the header).
#[must_use]
pub fn glyph(icon: ViewIcon, mode: IconMode) -> &'static str {
    match mode {
        IconMode::Nerd => nerd(icon),
        IconMode::Unicode | IconMode::Ascii => initial(icon),
    }
}

/// The glyph of the collapse button in the expanded header: a double chevron pointing right (the panel goes to the
/// right edge). Nerd `nf-md-chevron_double_right` (U+F013E), unicode `»`, ascii `>>`.
#[must_use]
pub fn collapse_glyph(mode: IconMode) -> &'static str {
    match mode {
        IconMode::Nerd => "\u{F013E}",
        IconMode::Unicode => "»",
        IconMode::Ascii => ">>",
    }
}

/// The glyph of the expand button at the foot of the rail: a double chevron pointing left (the panel comes back).
/// Nerd `nf-md-chevron_double_left` (U+F013D), unicode `«`, ascii `<<`.
#[must_use]
pub fn expand_glyph(mode: IconMode) -> &'static str {
    match mode {
        IconMode::Nerd => "\u{F013D}",
        IconMode::Unicode => "«",
        IconMode::Ascii => "<<",
    }
}

/// Columns of the collapse and expand glyphs of `mode` (both are as wide as each other).
#[must_use]
pub fn button_width(mode: IconMode) -> u16 {
    u16::try_from(collapse_glyph(mode).width().max(expand_glyph(mode).width())).unwrap_or(1)
}

/// Columns of the widest glyph of `mode`: the cells a header slot reserves for the glyph.
#[must_use]
pub fn cell_width(mode: IconMode) -> u16 {
    ALL.iter()
        .map(|&icon| u16::try_from(glyph(icon, mode).width()).unwrap_or(1))
        .max()
        .unwrap_or(1)
}

/// Every view icon.
pub const ALL: [ViewIcon; 14] = [
    ViewIcon::Agents,
    ViewIcon::Diagram,
    ViewIcon::Browser,
    ViewIcon::Files,
    ViewIcon::Todo,
    ViewIcon::Tests,
    ViewIcon::Git,
    ViewIcon::Notes,
    ViewIcon::Usage,
    ViewIcon::Logs,
    ViewIcon::Jobs,
    ViewIcon::Board,
    ViewIcon::Server,
    ViewIcon::Settings,
];

/// Nerd Font glyphs (Material Design set `nf-md-*`, plus `nf-dev-git_branch`). Each code point is the one the Nerd
/// Fonts cheat sheet gives for the name in the comment; the test `nerd_codepoints_match_the_cheat_sheet` pins them.
/// The approved mock (`side-tabs/v2.html`) matches these since P7; its glyphs for diagram, todo, git and logs had
/// been wrong.
fn nerd(icon: ViewIcon) -> &'static str {
    match icon {
        ViewIcon::Agents => "\u{F06A9}",   // nf-md-robot
        ViewIcon::Browser => "\u{F059F}",  // nf-md-web
        ViewIcon::Files => "\u{F0256}",    // nf-md-folder_outline
        ViewIcon::Diagram => "\u{F1049}",  // nf-md-graph
        ViewIcon::Todo => "\u{F0135}",     // nf-md-checkbox_marked_outline
        ViewIcon::Tests => "\u{F0096}",    // nf-md-flask_outline
        ViewIcon::Git => "\u{F02A2}",      // nf-md-git
        ViewIcon::Notes => "\u{F11D7}",    // nf-md-note_text_outline
        ViewIcon::Usage => "\u{F0128}",    // nf-md-chart_bar
        ViewIcon::Logs => "\u{F021A}",     // nf-md-text_box
        ViewIcon::Jobs => "\u{F018D}",     // nf-md-console
        ViewIcon::Board => "\u{F0A1D}",    // nf-md-view_dashboard
        ViewIcon::Server => "\u{F048B}",   // nf-md-server
        ViewIcon::Settings => "\u{F0493}", // nf-md-cog
    }
}

/// The view's initial, a letter every font draws: its name's first letter, except Tests (`R`, for runs) since Todo has
/// the `T`. Unicode and ascii use the same letters.
fn initial(icon: ViewIcon) -> &'static str {
    match icon {
        ViewIcon::Agents => "A",
        ViewIcon::Diagram => "D",
        ViewIcon::Browser => "B",
        ViewIcon::Files => "F",
        ViewIcon::Todo => "T",
        ViewIcon::Tests => "R",
        ViewIcon::Git => "G",
        ViewIcon::Notes => "N",
        ViewIcon::Usage => "U",
        ViewIcon::Logs => "L",
        ViewIcon::Jobs => "J",
        ViewIcon::Board => "K",
        ViewIcon::Server => "S",
        // Settings takes C: Server has the S.
        ViewIcon::Settings => "C",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nerd_codepoints() {
        assert_eq!(glyph(ViewIcon::Agents, IconMode::Nerd), "\u{F06A9}");
        assert_eq!(glyph(ViewIcon::Browser, IconMode::Nerd), "\u{F059F}");
        assert_eq!(glyph(ViewIcon::Files, IconMode::Nerd), "\u{F0256}");
        assert_eq!(glyph(ViewIcon::Diagram, IconMode::Nerd), "\u{F1049}");
        assert_eq!(glyph(ViewIcon::Todo, IconMode::Nerd), "\u{F0135}");
        assert_eq!(glyph(ViewIcon::Tests, IconMode::Nerd), "\u{F0096}");
        assert_eq!(glyph(ViewIcon::Git, IconMode::Nerd), "\u{F02A2}");
        assert_eq!(glyph(ViewIcon::Notes, IconMode::Nerd), "\u{F11D7}");
        assert_eq!(glyph(ViewIcon::Usage, IconMode::Nerd), "\u{F0128}");
        assert_eq!(glyph(ViewIcon::Logs, IconMode::Nerd), "\u{F021A}");
        assert_eq!(glyph(ViewIcon::Jobs, IconMode::Nerd), "\u{F018D}");
    }

    /// Each Nerd glyph is the code point the Nerd Fonts cheat sheet (glyphnames, v3.5.1) gives for its name. The four
    /// that the mock had wrong (diagram, todo, git, logs) are pinned here so a later edit cannot drift from the names.
    #[test]
    fn nerd_codepoints_match_the_cheat_sheet() {
        // nf-md-graph
        assert_eq!(glyph(ViewIcon::Diagram, IconMode::Nerd), "\u{F1049}");
        // nf-md-checkbox_marked_outline (not nf-md-checkbox_marked, U+F0132)
        assert_eq!(glyph(ViewIcon::Todo, IconMode::Nerd), "\u{F0135}");
        // nf-md-flask_outline
        assert_eq!(glyph(ViewIcon::Tests, IconMode::Nerd), "\u{F0096}");
        // nf-md-git (the Material range like the other tabs: the Devicons git_branch U+E725 is outside it and blank in
        // the operator's font)
        assert_eq!(glyph(ViewIcon::Git, IconMode::Nerd), "\u{F02A2}");
        // nf-md-note_text_outline
        assert_eq!(glyph(ViewIcon::Notes, IconMode::Nerd), "\u{F11D7}");
        // nf-md-cog
        assert_eq!(glyph(ViewIcon::Settings, IconMode::Nerd), "\u{F0493}");
        // nf-md-text_box (not nf-md-text, U+F09A8)
        assert_eq!(glyph(ViewIcon::Logs, IconMode::Nerd), "\u{F021A}");
        assert_eq!(glyph(ViewIcon::Jobs, IconMode::Nerd), "\u{F018D}");
    }

    /// The collapse and expand buttons: nf-md-chevron_double_right U+F013E and nf-md-chevron_double_left U+F013D
    /// (Nerd Fonts glyphnames.json v3.5.1), `»`/`«` in unicode, `>>`/`<<` in ascii.
    #[test]
    fn button_glyphs_match_the_cheat_sheet() {
        assert_eq!(collapse_glyph(IconMode::Nerd), "\u{F013E}");
        assert_eq!(expand_glyph(IconMode::Nerd), "\u{F013D}");
        assert_eq!(collapse_glyph(IconMode::Unicode), "»");
        assert_eq!(expand_glyph(IconMode::Unicode), "«");
        assert_eq!(collapse_glyph(IconMode::Ascii), ">>");
        assert_eq!(expand_glyph(IconMode::Ascii), "<<");
        assert_eq!(button_width(IconMode::Nerd), 1);
        assert_eq!(button_width(IconMode::Unicode), 1);
        assert_eq!(button_width(IconMode::Ascii), 2);
    }

    /// Every Nerd tab glyph is in the Material Design range (U+F0000..U+F1FFF) the other tabs use, so one font covers the strip.
    #[test]
    fn every_nerd_glyph_is_in_the_material_range() {
        for icon in ALL {
            let n = u32::from(glyph(icon, IconMode::Nerd).chars().next().unwrap_or('\0'));
            assert!(
                (0xF0000..0xF2000).contains(&n),
                "{icon:?} U+{n:X} is outside the Material range"
            );
        }
    }

    #[test]
    fn every_view_has_a_glyph_in_every_mode() {
        for icon in ALL {
            for mode in [IconMode::Nerd, IconMode::Unicode, IconMode::Ascii] {
                assert!(!glyph(icon, mode).is_empty(), "{icon:?} {mode:?}");
            }
        }
    }

    #[test]
    fn nerd_and_unicode_glyphs_are_single_cell() {
        for icon in ALL {
            for mode in [IconMode::Nerd, IconMode::Unicode] {
                let g = glyph(icon, mode);
                assert_eq!(g.width(), 1, "{icon:?} {mode:?}");
                assert_eq!(g.chars().count(), 1, "{icon:?} {mode:?} is one code point");
            }
        }
        assert_eq!(cell_width(IconMode::Nerd), 1);
        assert_eq!(cell_width(IconMode::Unicode), 1);
    }

    /// The unicode and ascii tabs are one letter each, every view a different one (the narrow strip is clicked by it).
    #[test]
    fn unicode_and_ascii_tabs_are_distinct_initials() {
        let mut seen = std::collections::HashSet::new();
        for icon in ALL {
            for mode in [IconMode::Unicode, IconMode::Ascii] {
                let g = glyph(icon, mode);
                assert_eq!(g.len(), 1, "{icon:?} {mode:?}: one ASCII letter");
                assert!(g.chars().all(|c| c.is_ascii_uppercase()), "{icon:?} {mode:?}: {g}");
            }
            assert!(
                seen.insert(glyph(icon, IconMode::Unicode)),
                "{icon:?} shares its initial"
            );
        }
    }

    #[test]
    fn ascii_glyphs_are_plain_ascii_and_fit_the_slot() {
        assert_eq!(glyph(ViewIcon::Agents, IconMode::Ascii), "A");
        assert_eq!(glyph(ViewIcon::Browser, IconMode::Ascii), "B");
        assert_eq!(glyph(ViewIcon::Files, IconMode::Ascii), "F");
        assert_eq!(glyph(ViewIcon::Diagram, IconMode::Ascii), "D");
        assert_eq!(glyph(ViewIcon::Todo, IconMode::Ascii), "T");
        assert_eq!(glyph(ViewIcon::Tests, IconMode::Ascii), "R");
        assert_eq!(glyph(ViewIcon::Git, IconMode::Ascii), "G");
        assert_eq!(glyph(ViewIcon::Notes, IconMode::Ascii), "N");
        assert_eq!(glyph(ViewIcon::Usage, IconMode::Ascii), "U");
        assert_eq!(glyph(ViewIcon::Logs, IconMode::Ascii), "L");
        for icon in ALL {
            let g = glyph(icon, IconMode::Ascii);
            assert!(g.is_ascii(), "{icon:?} is ASCII");
            assert!(
                g.width() <= usize::from(cell_width(IconMode::Ascii)),
                "{icon:?} fits the slot"
            );
        }
        assert_eq!(cell_width(IconMode::Ascii), 1);
    }
}
