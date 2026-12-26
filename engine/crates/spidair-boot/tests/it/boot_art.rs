//! The glyph tier of the welcome and the boot animation (`glyph::GlyphTier`). The nerd tier draws the mascot, the terminal's
//! sextant or quadrant art; the unicode and ascii tiers draw no mascot at all: the welcome has no art column, and the boot
//! animation does not play (its scene paints nothing). The tier is the TUI's resolved icon mode; these tests pass it in
//! directly.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_boot::first_frame::FirstFrame;
use spidair_boot::glyph::{GlyphMode, GlyphTier, tier_glyph};
use spidair_boot::pose::pose_at;
use spidair_boot::scene::paint_with;
use spidair_boot::welcome_data::{
    self, Recent, TodoItem, UsageSlot, WelcomeProvider, WelcomeSession, WelcomeTodo, WelcomeUsage,
};
use spidair_testkit::repertoire::in_repertoire;
use spidair_theme::Theme;

const W: u16 = 100;
const H: u16 = 30;
/// The spider's area of the nerd welcome: one column of margin, then 34 by 15 cells (`SCENE_COLS` and `SCENE_ROWS` of
/// welcome.ts).
const SPIDER: Rect = Rect::new(1, 0, 34, 15);

/// A console: none of the variables a known terminal sets. The tier does not depend on the environment, but the sextant
/// set does (the nerd tier), so the sextant test pins it.
fn windows_terminal(name: &str) -> Option<String> {
    (name == "WT_SESSION").then(|| "1".to_owned())
}

/// One screen of the welcome on an empty transcript, drawn by `first`.
fn welcome(first: &FirstFrame) -> Buffer {
    let area = Rect::new(0, 0, W, H);
    let mut buf = Buffer::empty(area);
    first.draw_if_empty(&mut buf, area, true);
    buf
}

/// The characters of the spider's area of `buf`.
fn spider_chars(buf: &Buffer) -> Vec<char> {
    let mut chars = Vec::new();
    for y in SPIDER.y..SPIDER.bottom() {
        for x in SPIDER.x..SPIDER.right() {
            chars.extend(buf[(x, y)].symbol().chars());
        }
    }
    chars
}

/// The characters of the whole buffer.
fn all_chars(buf: &Buffer) -> Vec<char> {
    buf.content.iter().flat_map(|c| c.symbol().chars()).collect()
}

/// The symbols of the buffer, one line per row.
fn text(buf: &Buffer) -> String {
    (0..H)
        .map(|y| (0..W).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A welcome with a todo list (one item in progress, one pending) and a usage window, so every section draws.
fn realistic() -> Recent {
    Recent {
        sessions: vec![WelcomeSession {
            id: "s1".into(),
            title: "fix the boot scene timing".into(),
            named: true,
            model: Some("claude-opus-4-1".into()),
            mtime_ms: 1,
        }],
        todo: Some(WelcomeTodo {
            done: 1,
            total: 3,
            open: vec![
                TodoItem {
                    text: "wire the welcome into the app".into(),
                    in_progress: true,
                },
                TodoItem {
                    text: "snapshot review".into(),
                    in_progress: false,
                },
            ],
        }),
        extensions: 3,
        context_files: 2,
        usage: WelcomeUsage {
            fetched_at_ms: None,
            providers: vec![WelcomeProvider {
                label: "Anthropic".into(),
                slots: [
                    Some(UsageSlot {
                        pct: 40.0,
                        resets_at_ms: None,
                        limited: false,
                    }),
                    None,
                    None,
                ],
                note: None,
            }],
        },
    }
}

/// The nerd welcome draws the terminal's own spider art, which is not the console repertoire's characters.
#[test]
fn nerd_welcome_draws_the_spider() {
    let mut first = FirstFrame::new(welcome_data::placeholder());
    first.set_env(windows_terminal);
    first.set_glyphs(GlyphTier::Nerd);
    let chars = spider_chars(&welcome(&first));
    assert!(chars.iter().any(|&c| c != ' '), "the spider is drawn");
    assert!(
        chars.iter().any(|&c| !in_repertoire(c)),
        "the terminal's glyphs: {chars:?}"
    );
}

/// Without the mascot the welcome has no art column: the first line starts at column 0 (the nerd tier starts it after
/// the spider's column).
#[test]
fn the_welcome_starts_at_column_zero_without_art() {
    for tier in [GlyphTier::Unicode, GlyphTier::Ascii] {
        let mut first = FirstFrame::new(welcome_data::placeholder());
        first.set_glyphs(tier);
        let screen = text(&welcome(&first));
        assert!(
            screen.starts_with("s p i d a i r"),
            "{tier:?}: the title is at column 0:\n{screen}"
        );
    }
    let mut nerd = FirstFrame::new(welcome_data::placeholder());
    nerd.set_glyphs(GlyphTier::Nerd);
    assert!(
        !text(&welcome(&nerd)).starts_with("s p i d a i r"),
        "nerd: the title is beside the spider"
    );
}

/// The whole unicode-tier welcome, with its todo marks, usage bar and session list: every character is in the console
/// repertoire.
#[test]
fn unicode_welcome_uses_only_the_console_repertoire() {
    let mut first = FirstFrame::new(welcome_data::placeholder());
    first.set_glyphs(GlyphTier::Unicode);
    first.set_recent(realistic());
    first.input_seen();
    let screen = welcome(&first);
    assert!(
        text(&screen).contains("wire the welcome"),
        "the todo list is drawn:\n{}",
        text(&screen)
    );
    assert!(
        text(&screen).contains("» "),
        "the in-progress mark is drawn:\n{}",
        text(&screen)
    );
    for ch in all_chars(&screen) {
        assert!(
            in_repertoire(ch),
            "{ch:?} is not in the console repertoire:\n{}",
            text(&screen)
        );
    }
}

/// The ascii-tier welcome with the same realistic screen (todo list, usage bar, sessions): every character is ASCII, and
/// the rules, bars and dots of the unicode tier are drawn with ASCII of the same width.
#[test]
fn ascii_welcome_is_pure_ascii() {
    let mut first = FirstFrame::new(welcome_data::placeholder());
    first.set_glyphs(GlyphTier::Ascii);
    first.set_recent(realistic());
    first.input_seen();
    let screen = welcome(&first);
    assert!(
        text(&screen).contains("wire the welcome"),
        "the todo list is drawn:\n{}",
        text(&screen)
    );
    for ch in all_chars(&screen) {
        assert!(ch.is_ascii(), "{ch:?} is not ASCII:\n{}", text(&screen));
    }
}

/// The unicode and ascii tiers draw no spider: the boot scene paints no cell at any stage of the timeline.
#[test]
fn unicode_and_ascii_boot_scene_paints_nothing() {
    let console = |_: &str| -> Option<String> { None };
    for tier in [GlyphTier::Unicode, GlyphTier::Ascii] {
        for t_ms in [0.0, 1200.0, 3000.0, 6000.0] {
            let mut buf = Buffer::empty(Rect::new(0, 0, 40, 30));
            paint_with(&mut buf, &pose_at(t_ms, 30), &Theme::default(), &console, tier);
            let chars = all_chars(&buf);
            assert!(chars.iter().all(|&c| c == ' '), "{tier:?} at {t_ms} ms: {chars:?}");
        }
    }
}

/// Each tier names its spider's glyph set: the nerd tier the terminal's sextant or quadrant set (which
/// `SPIDAIR_GLYPHS` may force); the unicode and ascii tiers none.
#[test]
fn each_tier_names_its_glyph_set() {
    let quadrant = |name: &str| (name == "SPIDAIR_GLYPHS").then(|| "quadrant".to_owned());
    assert_eq!(tier_glyph(GlyphTier::Nerd, &quadrant), Some(GlyphMode::Quadrant));
    assert_eq!(tier_glyph(GlyphTier::Unicode, &quadrant), None);
    assert_eq!(tier_glyph(GlyphTier::Ascii, &quadrant), None);
}
