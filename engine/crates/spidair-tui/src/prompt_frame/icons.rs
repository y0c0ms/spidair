//! Every glyph of the prompt frame. Each glyph is one code point and one terminal cell wide.
//!
//! Port of the Node `icons.ts`: [`UNICODE`] and [`ASCII`] are the two modes, selected by the config key
//! `status-line.icons`.

/// The two icon sets of the prompt frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconMode {
    /// Braille spinner, box drawing and symbols.
    Unicode,
    /// Plain ASCII for terminals whose fonts lack the symbols.
    Ascii,
    /// The unicode set, plus Nerd Font glyphs for the side panel's view icons (the terminal font needs them).
    Nerd,
}

/// Every glyph the prompt frame uses.
#[derive(Debug, PartialEq, Eq)]
pub struct Glyphs {
    /// Spinner frames of a live run.
    pub spinner: &'static [&'static str],
    /// Folder item.
    pub folder: &'static str,
    /// Branch item.
    pub branch: &'static str,
    /// Prefix of the untracked count after the branch.
    pub dirty_prefix: &'static str,
    /// Input tokens.
    pub up: &'static str,
    /// Output tokens.
    pub down: &'static str,
    /// Cache hit rate.
    pub cache_hit: &'static str,
    /// Context-window symbol in the bottom row, before the percent.
    pub context: &'static str,
    /// Thinking tokens.
    pub think_tokens: &'static str,
    /// Decode speed.
    pub speed: &'static str,
    /// Running background jobs, before the count.
    pub jobs: &'static str,
    /// Answer duration.
    pub duration: &'static str,
    /// Time to first token.
    pub ttft: &'static str,
    /// Separator between items.
    pub separator: &'static str,
    /// Top border corner, before the first item.
    pub frame_top: &'static str,
    /// Bottom border corner, before the first item.
    pub frame_bottom: &'static str,
    /// Top border corner, after the rule.
    pub frame_top_end: &'static str,
    /// Bottom border corner, after the rule.
    pub frame_bottom_end: &'static str,
    /// Side of each text row.
    pub side: &'static str,
    /// Rule cell of the borders.
    pub fill: &'static str,
    /// Mark that replaces the cut end of a shortened name.
    pub ellipsis: &'static str,
    /// Thinking effort glyphs, indexed off, minimal, low, medium, high, xhigh, max.
    pub thinking_level: [&'static str; 7],
    /// Model state glyphs, indexed loading, ready, swapping, busy, blocked, stopping.
    pub state: [&'static str; 6],
}

/// The unicode glyph set.
pub static UNICODE: Glyphs = Glyphs {
    spinner: &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
    folder: "⌂",
    branch: "⑂",
    dirty_prefix: "?",
    up: "↑",
    down: "↓",
    cache_hit: "⟲",
    context: "⛁",
    think_tokens: "✦",
    speed: "↯",
    jobs: "⚙",
    duration: "◷",
    ttft: "◷",
    separator: "›",
    frame_top: "╭─",
    frame_bottom: "╰─",
    frame_top_end: "╮",
    frame_bottom_end: "╯",
    side: "│",
    fill: "─",
    ellipsis: "…",
    thinking_level: ["○", "◔", "◔", "◑", "◕", "●", "⦿"],
    state: ["⟳", "●", "⇄", "◌", "⊘", "⇥"],
};

/// The ASCII glyph set.
pub static ASCII: Glyphs = Glyphs {
    spinner: &["|", "/", "-", "\\"],
    folder: "/",
    branch: "^",
    dirty_prefix: "?",
    up: "^",
    down: "v",
    cache_hit: "~",
    context: "%",
    think_tokens: "+",
    speed: ">",
    jobs: "&",
    duration: "@",
    ttft: "t",
    separator: "|",
    frame_top: "+-",
    frame_bottom: "+-",
    frame_top_end: "+",
    frame_bottom_end: "+",
    side: "|",
    fill: "-",
    ellipsis: ".",
    thinking_level: ["o", ".", ".", "-", "+", "*", "#"],
    state: ["~", "+", "%", "o", "!", ">"],
};

/// The glyph set of `mode`.
pub fn glyphs(mode: IconMode) -> &'static Glyphs {
    match mode {
        IconMode::Unicode | IconMode::Nerd => &UNICODE,
        IconMode::Ascii => &ASCII,
    }
}

/// Config value to mode: `"ascii"` is ascii, `"unicode"` is unicode, `"nerd"` and anything else is nerd (the default).
/// The prompt frame draws the same glyphs for nerd as for unicode; only the side panel's view icons differ.
pub fn parse_icon_mode(value: &str) -> IconMode {
    match value {
        "ascii" => IconMode::Ascii,
        "unicode" => IconMode::Unicode,
        _ => IconMode::Nerd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_glyph_sets() {
        assert_eq!(parse_icon_mode("ascii"), IconMode::Ascii);
        assert_eq!(parse_icon_mode("nerd"), IconMode::Nerd);
        assert_eq!(parse_icon_mode("unicode"), IconMode::Unicode);
        assert_eq!(parse_icon_mode("anything"), IconMode::Nerd);
        assert_eq!(parse_icon_mode(""), IconMode::Nerd);
        assert_eq!(parse_icon_mode("ASCII"), IconMode::Nerd);
        assert_eq!(glyphs(IconMode::Nerd), &UNICODE);
        assert_eq!(glyphs(IconMode::Unicode), &UNICODE);
        assert_eq!(glyphs(IconMode::Ascii), &ASCII);
    }
}
