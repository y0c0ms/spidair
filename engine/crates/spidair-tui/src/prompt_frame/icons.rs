//! Every glyph of the prompt frame. Each glyph is one code point and one terminal cell wide.
//!
//! Port of the Node `icons.ts`: [`UNICODE`] and [`ASCII`] are the two modes, selected by the config key
//! `status-line.icons` (`auto`, `nerd`, `unicode` or `ascii`) and by `SPIDAIR_GLYPHS`. [`GlyphSetting`] is what a value
//! names, [`detect_mode`] what `auto` picks, [`resolve`] the mode in force.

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

impl IconMode {
    /// The name the glyph tier has in settings files: `nerd`, `unicode` or `ascii` (what [`parse_icon_mode`] reads).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unicode => "unicode",
            Self::Ascii => "ascii",
            Self::Nerd => "nerd",
        }
    }
}

/// Every glyph of the UI: the prompt frame, the footer, the transcript and the side panel. [`NERD`], [`UNICODE`] and
/// [`ASCII`] are the three sets; the unicode set draws only the console repertoire.
#[derive(Debug, PartialEq, Eq)]
pub struct Glyphs {
    /// Spinner frames of a live run.
    pub spinner: &'static [&'static str],
    /// Folder item.
    pub folder: &'static str,
    /// Branch item. The changed-file counts after it use the plain signs `~`, `+` and `-` in every tier.
    pub branch: &'static str,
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
    /// The bullet of a tool call and of a running or idle agent.
    pub mark: &'static str,
    /// A failed call or answer.
    pub failed: &'static str,
    /// A finished item (a ticked step, a saved note).
    pub done: &'static str,
    /// The prompt mark of a sent message and the selection pointer of a list.
    pub pointer: &'static str,
    /// A tree node that is open.
    pub open: &'static str,
    /// A tree node that is closed.
    pub closed: &'static str,
    /// The filled cell of a progress bar.
    pub bar_full: &'static str,
    /// The empty cell of a progress bar.
    pub bar_empty: &'static str,
    /// The bar at the edge of a selected Jobs row, of a changed diff line and of an overlay's typed text.
    pub edge_bar: &'static str,
    /// The corner that hangs a tool's result under its header.
    pub tail: &'static str,
    /// The mark of a note that is being edited.
    pub editing: &'static str,
    /// The box of an open reminder.
    pub box_open: &'static str,
    /// The box of a checked reminder.
    pub box_done: &'static str,
    /// A todo step not started.
    pub pending: &'static str,
    /// A todo step in progress.
    pub in_progress: &'static str,
    /// A todo step that is blocked.
    pub blocked: &'static str,
    /// An agent that is queued.
    pub queued: &'static str,
    /// An agent that is stopped.
    pub stopped: &'static str,
    /// The role mark of a manager.
    pub star: &'static str,
    /// The role mark of a lead.
    pub diamond: &'static str,
    /// A plain file in the Files tree.
    pub file: &'static str,
    /// A provider configured outside the settings.
    pub external: &'static str,
    /// The search mark of the find bar.
    pub find: &'static str,
    /// The reload button of the browser header.
    pub reload: &'static str,
    /// The pick button of the browser header.
    pub pick: &'static str,
    /// A worker that is not nested under another.
    pub small: &'static str,
    /// A plain item: a note without a box, a notice with no level.
    pub dot: &'static str,
    /// The arrow that shows a list is cut before the view.
    pub before: &'static str,
    /// The arrow that shows a list is cut after the view.
    pub after: &'static str,
    /// The status mark of a Jobs row, drawn in the row's colour.
    pub job_mark: &'static str,
}

/// The nerd glyph set: the symbols of the terminals that draw them (`WezTerm`, `Ghostty`, `herdr`), with the sextant art.
pub static NERD: Glyphs = Glyphs {
    spinner: &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
    folder: "⌂",
    branch: "\u{F062C}", // nf-md-source_branch
    up: "↑",
    down: "↓",
    cache_hit: "⟲",
    context: "⛁",
    think_tokens: "✦",
    speed: "↯",
    jobs: "⚙",
    duration: "◷",
    ttft: "◷",
    separator: "\u{F0142}", // nf-md-chevron_right
    frame_top: "╭─",
    frame_bottom: "╰─",
    frame_top_end: "╮",
    frame_bottom_end: "╯",
    side: "│",
    fill: "─",
    ellipsis: "…",
    thinking_level: ["○", "◔", "◔", "◑", "◕", "●", "⦿"],
    state: ["⟳", "●", "⇄", "◌", "⊘", "⇥"],
    mark: "●",
    failed: "✗",
    done: "✓",
    pointer: "❯",
    open: "▾",
    closed: "▸",
    bar_full: "▰",
    bar_empty: "▱",
    edge_bar: "▌",
    tail: "↳",
    editing: "✎",
    box_open: "☐",
    box_done: "☑",
    pending: "○",
    in_progress: "◐",
    blocked: "⊘",
    queued: "◌",
    star: "★",
    diamond: "◆",
    stopped: "■",
    file: "▯",
    external: "◇",
    find: "⌕",
    reload: "↻",
    pick: "⌖",
    small: "▪",
    dot: "·",
    before: "◂",
    after: "▸",
    job_mark: "●",
};

/// The unicode glyph set: only characters every default Windows console font draws (`spidair_testkit::repertoire`).
pub static UNICODE: Glyphs = Glyphs {
    spinner: &["-", "\\", "|", "/"],
    folder: "/",
    branch: "±",
    up: "↑",
    down: "↓",
    cache_hit: "~",
    context: "ctx",
    think_tokens: "+",
    speed: "»",
    jobs: "&",
    duration: "@",
    ttft: "t",
    separator: "|",
    frame_top: "╭─",
    frame_bottom: "╰─",
    frame_top_end: "╮",
    frame_bottom_end: "╯",
    side: "│",
    fill: "─",
    ellipsis: "…",
    thinking_level: ["", "", "", "", "", "", ""],
    state: ["~", "•", "=", "o", "!", ">"],
    mark: "•",
    failed: "×",
    done: "+",
    pointer: ">",
    open: "v",
    closed: ">",
    bar_full: "━",
    bar_empty: "─",
    edge_bar: "┃",
    tail: "└",
    editing: "/",
    box_open: "o",
    box_done: "x",
    pending: "·",
    in_progress: "»",
    blocked: "!",
    queued: ".",
    star: "*",
    diamond: "+",
    stopped: "#",
    file: "·",
    external: "=",
    find: "?",
    reload: "r",
    pick: "+",
    small: "-",
    before: "<",
    after: ">",
    dot: "·",
    job_mark: "•",
};

/// The ASCII glyph set.
pub static ASCII: Glyphs = Glyphs {
    spinner: &["|", "/", "-", "\\"],
    folder: "/",
    branch: "^",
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
    mark: "*",
    failed: "x",
    done: "+",
    pointer: ">",
    open: "v",
    closed: ">",
    bar_full: "#",
    bar_empty: "-",
    edge_bar: "▌",
    tail: "\\",
    editing: "/",
    box_open: "o",
    box_done: "x",
    pending: "-",
    in_progress: ">",
    blocked: "!",
    queued: ".",
    star: "*",
    diamond: "+",
    stopped: "#",
    file: "*",
    external: "=",
    find: "?",
    reload: "r",
    pick: "+",
    small: "-",
    before: "<",
    after: ">",
    dot: ".",
    job_mark: "*",
};

/// The glyph set of `mode`.
pub fn glyphs(mode: IconMode) -> &'static Glyphs {
    match mode {
        IconMode::Nerd => &NERD,
        IconMode::Unicode => &UNICODE,
        IconMode::Ascii => &ASCII,
    }
}

/// Config value to mode: `"ascii"` is ascii, `"unicode"` is unicode, `"nerd"` and anything else is nerd. Only the names
/// that are a set; a setting that may be `auto` is read with [`parse_glyph_setting`].
/// The nerd tier adds its branch and separator glyphs to the frame; the side panel's view icons differ too.
pub fn parse_icon_mode(value: &str) -> IconMode {
    match value {
        "ascii" => IconMode::Ascii,
        "unicode" => IconMode::Unicode,
        _ => IconMode::Nerd,
    }
}

/// What the user asks for: `auto` picks the set the terminal draws ([`detect_mode`]); the others name one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphSetting {
    /// The set the terminal supports.
    Auto,
    /// The set named outright.
    Set(IconMode),
}

/// The setting a value names (`status-line.icons`, `SPIDAIR_GLYPHS`, the `/settings` row): `auto`, `nerd`, `unicode`,
/// `ascii`, in any case. `sextant` and `quadrant` name the nerd set; the boot animation reads them for its art style
/// (`spidair_boot::glyph`). `None` for anything else.
#[must_use]
pub fn parse_glyph_setting(value: &str) -> Option<GlyphSetting> {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(GlyphSetting::Auto),
        "nerd" | "sextant" | "quadrant" => Some(GlyphSetting::Set(IconMode::Nerd)),
        "unicode" => Some(GlyphSetting::Set(IconMode::Unicode)),
        "ascii" => Some(GlyphSetting::Set(IconMode::Ascii)),
        _ => None,
    }
}

/// The set `auto` picks: nerd where the terminal bundles Nerd Font symbols (`WezTerm`, `Ghostty`, and `herdr`, which hides the
/// host terminal's variables, so it counts by its own `TERM_PROGRAM=herdr` or `HERDR_ENV`), else unicode. Windows
/// Terminal, a Windows console, the Linux VT and any unknown terminal get unicode. `kitty` is not picked: its version is
/// not in the environment, so a `kitty` user sets `nerd`. Ascii is never picked.
#[must_use]
pub fn detect_mode(env: &dyn Fn(&str) -> Option<String>) -> IconMode {
    let set = |name: &str| env(name).is_some_and(|v| !v.is_empty());
    let prog = env("TERM_PROGRAM").unwrap_or_default().to_ascii_lowercase();
    let bundles_nerd = set("WEZTERM_PANE")
        || set("WEZTERM_EXECUTABLE")
        || set("GHOSTTY_RESOURCES_DIR")
        || set("HERDR_ENV")
        || matches!(prog.as_str(), "wezterm" | "ghostty" | "herdr");
    if bundles_nerd {
        IconMode::Nerd
    } else {
        IconMode::Unicode
    }
}

/// The mode in force: the environment's setting when it names one, else the config's; `auto` is `detect`, the mode
/// [`detect_mode`] gave for the environment.
#[must_use]
pub fn resolve(env_setting: Option<GlyphSetting>, config_setting: GlyphSetting, detect: IconMode) -> IconMode {
    match env_setting.unwrap_or(config_setting) {
        GlyphSetting::Auto => detect,
        GlyphSetting::Set(mode) => mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn auto_is_nerd_in_wezterm_ghostty_and_herdr_and_unicode_elsewhere() {
        let nerd: [&[(&str, &str)]; 6] = [
            &[("WEZTERM_PANE", "3")],
            &[("WEZTERM_EXECUTABLE", "/usr/bin/wezterm")],
            &[("TERM_PROGRAM", "WezTerm")],
            &[("TERM_PROGRAM", "ghostty")],
            &[("GHOSTTY_RESOURCES_DIR", "/opt/ghostty")],
            &[("HERDR_ENV", "1"), ("HERDR_PANE_ID", "w0:p0")],
        ];
        for pairs in nerd {
            assert_eq!(detect_mode(&env_of(pairs)), IconMode::Nerd, "{pairs:?}");
        }
        let unicode: [&[(&str, &str)]; 5] = [
            &[("WT_SESSION", "1")],
            &[("KITTY_WINDOW_ID", "1")],
            &[("TERM", "linux")],
            &[("TERM_PROGRAM", "vscode")],
            &[],
        ];
        for pairs in unicode {
            assert_eq!(detect_mode(&env_of(pairs)), IconMode::Unicode, "{pairs:?}");
        }
    }

    #[test]
    fn herdr_counts_by_its_own_variables_in_any_host_terminal() {
        assert_eq!(detect_mode(&env_of(&[("TERM_PROGRAM", "herdr")])), IconMode::Nerd);
        assert_eq!(detect_mode(&env_of(&[("HERDR_ENV", "1")])), IconMode::Nerd);
    }

    #[test]
    fn a_setting_names_a_mode_and_the_art_styles_name_nerd() {
        assert_eq!(parse_glyph_setting(" AUTO "), Some(GlyphSetting::Auto));
        assert_eq!(parse_glyph_setting("nerd"), Some(GlyphSetting::Set(IconMode::Nerd)));
        assert_eq!(parse_glyph_setting("sextant"), Some(GlyphSetting::Set(IconMode::Nerd)));
        assert_eq!(parse_glyph_setting("quadrant"), Some(GlyphSetting::Set(IconMode::Nerd)));
        assert_eq!(
            parse_glyph_setting("unicode"),
            Some(GlyphSetting::Set(IconMode::Unicode))
        );
        assert_eq!(parse_glyph_setting("ascii"), Some(GlyphSetting::Set(IconMode::Ascii)));
        assert_eq!(parse_glyph_setting("emoji"), None);
        assert_eq!(parse_glyph_setting(""), None);
    }

    #[test]
    fn the_environment_setting_wins_over_the_config_and_auto_is_detected() {
        let env_unicode = Some(GlyphSetting::Set(IconMode::Unicode));
        assert_eq!(
            resolve(env_unicode, GlyphSetting::Set(IconMode::Nerd), IconMode::Nerd),
            IconMode::Unicode
        );
        assert_eq!(
            resolve(None, GlyphSetting::Set(IconMode::Ascii), IconMode::Nerd),
            IconMode::Ascii
        );
        assert_eq!(resolve(None, GlyphSetting::Auto, IconMode::Unicode), IconMode::Unicode);
        assert_eq!(
            resolve(
                Some(GlyphSetting::Auto),
                GlyphSetting::Set(IconMode::Ascii),
                IconMode::Nerd
            ),
            IconMode::Nerd
        );
    }

    /// Every glyph of a table, the spinner frames first.
    fn every_glyph(g: &Glyphs) -> Vec<&'static str> {
        let mut all: Vec<&'static str> = g.spinner.to_vec();
        all.extend([
            g.folder,
            g.branch,
            g.up,
            g.down,
            g.cache_hit,
            g.context,
            g.think_tokens,
            g.speed,
            g.jobs,
            g.duration,
            g.ttft,
            g.separator,
            g.frame_top,
            g.frame_bottom,
            g.frame_top_end,
            g.frame_bottom_end,
            g.side,
            g.fill,
            g.ellipsis,
            g.mark,
            g.failed,
            g.done,
            g.pointer,
            g.open,
            g.closed,
            g.bar_full,
            g.bar_empty,
            g.tail,
            g.editing,
            g.box_open,
            g.box_done,
            g.pending,
            g.in_progress,
            g.blocked,
            g.queued,
            g.stopped,
            g.star,
            g.diamond,
            g.file,
            g.external,
            g.find,
            g.reload,
            g.pick,
            g.small,
            g.dot,
            g.before,
            g.after,
        ]);
        all.extend(g.thinking_level);
        all.extend(g.state);
        all
    }

    /// The unicode tier draws only the console repertoire: every glyph of its table (the edge bar included, as the
    /// overlays, the Jobs rows and the diff view draw it), in every position of the frame, the footer, the transcript,
    /// the notes and the side panel.
    #[test]
    fn the_unicode_tier_draws_only_console_characters() {
        for glyph in every_glyph(&UNICODE).into_iter().chain([UNICODE.edge_bar]) {
            for c in glyph.chars() {
                assert!(
                    spidair_testkit::repertoire::in_repertoire(c),
                    "{c:?} in {glyph:?} is not in the repertoire"
                );
            }
        }
    }

    /// The ascii tier draws only ASCII.
    #[test]
    fn the_ascii_tier_draws_only_ascii() {
        for glyph in every_glyph(&ASCII) {
            assert!(glyph.is_ascii(), "{glyph:?} is not ASCII");
        }
    }

    /// The nerd tier keeps the symbols of its terminals, with the Nerd Font branch and converging-item chevrons the
    /// operator asked for (both in the Material range the operator's font draws).
    #[test]
    fn the_nerd_tier_keeps_its_symbols() {
        assert_eq!(NERD.mark, "●");
        assert_eq!(NERD.pointer, "❯");
        assert_eq!(NERD.branch, "\u{F062C}", "nf-md-source_branch");
        assert_eq!(NERD.separator, "\u{F0142}", "nf-md-chevron_right");
        assert_eq!(NERD.spinner[0], "⠋");
        // The plain tiers keep the console repertoire: branch and separator of their own, and the counts use only
        // `~`, `+` and `-` in every tier.
        assert_eq!(UNICODE.branch, "±");
        assert_eq!(ASCII.branch, "^");
        assert_eq!(UNICODE.separator, "|");
        assert_eq!(ASCII.separator, "|");
    }

    #[test]
    fn parse_and_glyph_sets() {
        assert_eq!(parse_icon_mode("ascii"), IconMode::Ascii);
        assert_eq!(parse_icon_mode("nerd"), IconMode::Nerd);
        assert_eq!(parse_icon_mode("unicode"), IconMode::Unicode);
        assert_eq!(parse_icon_mode("anything"), IconMode::Nerd);
        assert_eq!(parse_icon_mode(""), IconMode::Nerd);
        assert_eq!(parse_icon_mode("ASCII"), IconMode::Nerd);
        assert_eq!(glyphs(IconMode::Nerd), &NERD);
        assert_eq!(glyphs(IconMode::Unicode), &UNICODE);
        assert_eq!(glyphs(IconMode::Ascii), &ASCII);
    }
}
