//! The welcome screen: snapshots at four sizes with the placeholder and with realistic data, in the nerd tier and, without
//! the mascot, in the unicode and ascii tiers; the text it must show, the spider area it hands out, and that nothing
//! panics at tiny sizes.

use std::cell::Cell;

use insta::assert_snapshot;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_boot::glyph::{Depth, GlyphTier};
use spidair_boot::welcome::{Paint, height_for, height_for_with, render, render_with};
use spidair_boot::welcome_data::{
    Access, Activity, DayUse, Recent, UsageSlot, WelcomeData, WelcomeInfo, WelcomeProvider, WelcomeSession,
    WelcomeUsage, load, placeholder,
};

const NOW: u64 = 1_700_000_000_000;
const MIN: u64 = 60_000;
const HOUR: u64 = 60 * MIN;
const DAY: u64 = 24 * HOUR;

/// Realistic data: three earlier sessions, a 40 percent 5h window, a second provider with only a note, two
/// without a quota, and five weeks of use with a week off.
fn realistic() -> WelcomeData {
    let info = WelcomeInfo {
        version: "0.1.0".into(),
        model: Some("claude-opus-4-1".into()),
        extensions: 3,
        context_files: 2,
    };
    let session = |title: &str, named: bool, model: &str, age: u64| WelcomeSession {
        id: format!("id-{title}"),
        title: title.into(),
        named,
        model: Some(model.into()),
        mtime_ms: NOW - age,
    };
    let usage = WelcomeUsage {
        fetched_at_ms: Some(NOW - 4 * MIN),
        providers: vec![
            WelcomeProvider {
                label: "Anthropic".into(),
                access: Access::SignedIn,
                slots: [
                    Some(UsageSlot {
                        pct: 40.0,
                        resets_at_ms: Some(NOW + 4 * HOUR + 36 * MIN),
                        limited: false,
                    }),
                    Some(UsageSlot {
                        pct: 12.0,
                        resets_at_ms: Some(NOW + 6 * DAY + 15 * HOUR),
                        limited: false,
                    }),
                    None,
                ],
                note: None,
            },
            WelcomeProvider {
                label: "OpenAI".into(),
                access: Access::Key,
                slots: [None, None, None],
                note: Some("balance $4.20".into()),
            },
            WelcomeProvider {
                label: "OpenRouter".into(),
                access: Access::Key,
                slots: [None, None, None],
                note: None,
            },
            WelcomeProvider {
                label: "Gemini".into(),
                access: Access::Expired,
                slots: [None, None, None],
                note: None,
            },
        ],
    };
    let recent = Recent {
        sessions: vec![
            session("fix the boot scene timing", true, "claude-opus-4-1", 2 * MIN),
            session("how does the parser handle nested lists?", false, "gpt-5", 3 * HOUR),
            session("usage cache refactor", true, "claude-sonnet-4", 2 * DAY),
        ],
        extensions: 3,
        context_files: 2,
        usage,
        activity: Some(five_weeks()),
    };
    load(NOW, info, Some(recent), WelcomeUsage::empty())
}

/// The day of [`NOW`], a Tuesday (14 November 2023).
const TODAY: i32 = 19_675;

/// 36 days up to today: 10, 20, 30... answers a day, and a week without use.
fn five_weeks() -> Activity {
    let day = |i: u64| {
        let answers = if (12..19).contains(&i) { 0 } else { (i + 1) * 10 };
        DayUse {
            answers,
            sessions: u64::from(answers > 0),
            runs: 2,
            cost_usd: 1.5,
        }
    };
    Activity {
        first_day: TODAY - 35,
        today: TODAY,
        days: (0..36).map(day).collect(),
        counting: false,
    }
}

const PAINT: Paint = Paint {
    depth: Some(Depth::TrueColor),
    light: false,
};

/// The paint of a spider stub: a box of `#` over its area, so the layout shows where the spider goes.
fn spider_box(buf: &mut Buffer, area: Rect) {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            buf[(x, y)].set_symbol("#");
        }
    }
}

fn painted(cols: u16, rows: u16, data: &WelcomeData) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, cols, rows));
    render(&mut buf, Rect::new(0, 0, cols, rows), data, &spider_box);
    buf
}

/// [`painted`] in the glyph tier `tier`.
fn painted_in(cols: u16, rows: u16, data: &WelcomeData, tier: GlyphTier) -> Buffer {
    let mut buf = Buffer::empty(Rect::new(0, 0, cols, rows));
    render_with(&mut buf, Rect::new(0, 0, cols, rows), data, tier, PAINT, &spider_box);
    buf
}

/// The symbols of the buffer, one line per row, trailing blanks dropped.
fn text(buf: &Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in area.y..area.bottom() {
        let line: String = (area.x..area.right()).map(|x| buf[(x, y)].symbol()).collect();
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[test]
fn snapshot_placeholder_120x40() {
    assert_snapshot!("placeholder_120x40", text(&painted(120, 40, &placeholder())));
}

#[test]
fn snapshot_placeholder_100x30() {
    assert_snapshot!("placeholder_100x30", text(&painted(100, 30, &placeholder())));
}

#[test]
fn snapshot_placeholder_60x20() {
    assert_snapshot!("placeholder_60x20", text(&painted(60, 20, &placeholder())));
}

#[test]
fn snapshot_placeholder_40x14() {
    assert_snapshot!("placeholder_40x14", text(&painted(40, 14, &placeholder())));
}

#[test]
fn snapshot_realistic_120x40() {
    assert_snapshot!("realistic_120x40", text(&painted(120, 40, &realistic())));
}

#[test]
fn snapshot_realistic_100x30() {
    assert_snapshot!("realistic_100x30", text(&painted(100, 30, &realistic())));
}

#[test]
fn snapshot_realistic_60x20() {
    assert_snapshot!("realistic_60x20", text(&painted(60, 20, &realistic())));
}

#[test]
fn snapshot_realistic_40x14() {
    assert_snapshot!("realistic_40x14", text(&painted(40, 14, &realistic())));
}

#[test]
fn snapshot_unicode_placeholder_100x30() {
    assert_snapshot!(
        "unicode_placeholder_100x30",
        text(&painted_in(100, 30, &placeholder(), GlyphTier::Unicode))
    );
}

#[test]
fn snapshot_unicode_realistic_120x40() {
    assert_snapshot!(
        "unicode_realistic_120x40",
        text(&painted_in(120, 40, &realistic(), GlyphTier::Unicode))
    );
}

#[test]
fn snapshot_unicode_realistic_60x20() {
    assert_snapshot!(
        "unicode_realistic_60x20",
        text(&painted_in(60, 20, &realistic(), GlyphTier::Unicode))
    );
}

#[test]
fn snapshot_ascii_placeholder_100x30() {
    assert_snapshot!(
        "ascii_placeholder_100x30",
        text(&painted_in(100, 30, &placeholder(), GlyphTier::Ascii))
    );
}

#[test]
fn snapshot_ascii_realistic_120x40() {
    assert_snapshot!(
        "ascii_realistic_120x40",
        text(&painted_in(120, 40, &realistic(), GlyphTier::Ascii))
    );
}

#[test]
fn snapshot_ascii_realistic_60x20() {
    assert_snapshot!(
        "ascii_realistic_60x20",
        text(&painted_in(60, 20, &realistic(), GlyphTier::Ascii))
    );
}

/// The nerd tier hands the spider its area; the unicode and ascii tiers hand out an empty one at every width, so no
/// mascot is drawn there.
#[test]
fn only_the_nerd_tier_hands_out_a_spider_area() {
    let data = realistic();
    let seen = Cell::new(Rect::default());
    let spy = |_: &mut Buffer, area: Rect| seen.set(area);
    for (tier, w, h) in [
        (GlyphTier::Nerd, 100_u16, 30_u16),
        (GlyphTier::Unicode, 100, 30),
        (GlyphTier::Ascii, 100, 30),
        (GlyphTier::Unicode, 120, 40),
        (GlyphTier::Ascii, 120, 40),
    ] {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        render_with(&mut buf, Rect::new(0, 0, w, h), &data, tier, PAINT, &spy);
        let area = seen.get();
        if tier == GlyphTier::Nerd {
            assert!(
                area.width > 0 && area.height > 0,
                "nerd spider area empty at {w}x{h}: {area:?}"
            );
        } else {
            assert!(
                area.width == 0 || area.height == 0,
                "{tier:?} spider area not empty at {w}x{h}: {area:?}"
            );
        }
    }
}

#[test]
fn the_art_column_is_only_in_the_nerd_tier() {
    let data = realistic();
    let nerd = text(&painted(120, 40, &data));
    let unicode = text(&painted_in(120, 40, &data, GlyphTier::Unicode));
    let title_col = |s: &str| {
        s.lines()
            .find(|l| l.contains("s p i d a i r"))
            .and_then(|l| l.find("s p i d a i r"))
    };
    assert_eq!(
        title_col(&nerd),
        Some(39),
        "nerd: the header is beside the art column (the wide layout at 120 columns):\n{nerd}"
    );
    assert_eq!(
        title_col(&unicode),
        Some(0),
        "unicode: the header starts at column 0:\n{unicode}"
    );
}

#[test]
fn shows_title_version_and_hotkeys() {
    for data in [placeholder(), realistic()] {
        let s = text(&painted(100, 40, &data));
        assert!(s.contains("s p i d a i r"), "title missing:\n{s}");
        assert!(s.contains(&format!("v{}", data.info.version)), "version missing:\n{s}");
        assert!(s.contains("/hotkeys"), "hotkeys missing:\n{s}");
        assert!(s.contains("ctrl+l model"), "ctrl+l hint missing:\n{s}");
        assert!(
            s.contains("Type a task and press enter to start."),
            "the first step is missing:\n{s}"
        );
    }
}

#[test]
fn realistic_data_shows_sessions_providers_and_days() {
    let s = text(&painted(120, 40, &realistic()));
    assert!(s.contains("1 fix the boot scene"), "first session missing:\n{s}");
    assert!(s.contains("3 usage cache refact"), "third session missing:\n{s}");
    assert!(
        s.contains("alt+1-3 resume"),
        "the hint line names the resume keys:\n{s}"
    );
    assert!(!s.contains("Todo"), "the todo list left the first screen:\n{s}");
    assert!(s.contains("29 active days · 17 in a row"), "the totals:\n{s}");
    assert!(s.contains("OpenRouter key"), "a provider without a quota:\n{s}");
    assert!(
        s.contains("Gemini") && s.contains("expired"),
        "a sign-in that is over:\n{s}"
    );
    assert!(s.contains("40%"), "usage percentage missing:\n{s}");
    assert!(s.contains("balance $4.20"), "provider note missing:\n{s}");
}

#[test]
fn the_background_read_sets_the_counts_and_the_usage() {
    let mut data = placeholder();
    let s = text(&painted(120, 40, &data));
    assert!(
        s.contains("0 extensions") && !s.contains("context file"),
        "placeholder counts:\n{s}"
    );
    let usage = WelcomeUsage {
        fetched_at_ms: Some(NOW - 4 * MIN),
        providers: vec![WelcomeProvider {
            label: "Anthropic".into(),
            access: Access::SignedIn,
            slots: [
                Some(UsageSlot {
                    pct: 73.0,
                    resets_at_ms: Some(NOW + 2 * HOUR),
                    limited: false,
                }),
                None,
                None,
            ],
            note: None,
        }],
    };
    data.set_recent(Recent {
        sessions: Vec::new(),
        activity: None,
        extensions: 5,
        context_files: 1,
        usage,
    });
    // The arrival time is the wall clock; the fixture's times are relative to NOW.
    data.now_ms = NOW;
    let s = text(&painted(120, 40, &data));
    assert!(s.contains("5 extensions  ·  1 context file"), "the read counts:\n{s}");
    assert!(s.contains("time to the reset, 4m ago"), "the cache age:\n{s}");
    assert!(s.contains("2h"), "the reset countdown:\n{s}");
    assert!(s.contains("Anthropic"), "the cached provider:\n{s}");
    assert!(s.contains("73%"), "the cached window:\n{s}");
    assert!(!s.contains("none connected yet"), "a provider is connected:\n{s}");
}

#[test]
fn a_first_start_says_what_will_stand_where_nothing_is_yet() {
    let mut data = placeholder();
    let s = text(&painted(120, 40, &data));
    assert!(
        !s.contains("Resume") && !s.contains("Providers") && !s.contains("Activity"),
        "not read yet:\n{s}"
    );
    let recent = |counting| Recent {
        sessions: Vec::new(),
        activity: Some(Activity {
            counting,
            ..Activity::default()
        }),
        extensions: 0,
        context_files: 0,
        usage: WelcomeUsage::empty(),
    };
    data.set_recent(recent(true));
    let s = text(&painted(120, 40, &data));
    assert!(
        s.contains("no earlier sessions") && s.contains("none connected yet"),
        "{s}"
    );
    assert!(s.contains("Counting your sessions for the first time."), "{s}");
    assert!(!s.contains("alt+1-3 resume"), "nothing to resume:\n{s}");
    data.set_recent(recent(false));
    let s = text(&painted(120, 40, &data));
    assert!(s.contains("fills a square here."), "{s}");
}

/// Where the colour cannot say how much, the sign does; a day without use is not a day without a record.
#[test]
fn the_steps_are_told_apart_in_sixteen_colours_and_in_ascii() {
    let data = realistic();
    let drawn = |tier, depth| {
        let mut buf = Buffer::empty(Rect::new(0, 0, 120, 40));
        let area = buf.area;
        render_with(&mut buf, area, &data, tier, Paint { depth, light: false }, &spider_box);
        text(&buf)
    };
    let sixteen = drawn(GlyphTier::Unicode, None);
    assert!(sixteen.contains("less -░▒▓█ more"), "{sixteen}");
    let ascii = drawn(GlyphTier::Ascii, None);
    assert!(ascii.contains("less .-+*# more"), "{ascii}");
    let colour = drawn(GlyphTier::Unicode, Some(Depth::Ansi256));
    assert!(colour.contains("less ▄▄▄▄▄ more"), "{colour}");
}

/// The graph is whole or not there: a low screen keeps the providers and the sessions.
#[test]
fn a_low_screen_has_no_half_graph() {
    let s = text(&painted(120, 24, &realistic()));
    assert!(
        !s.contains("Activity") && s.contains("Providers") && s.contains("Resume"),
        "{s}"
    );
}

/// 80 by 24 is the size many terminals open with, and the prompt takes some of it: the sessions were below the edge, where
/// nobody saw them.
#[test]
fn a_low_screen_still_shows_the_sessions_and_the_first_step() {
    let data = realistic();
    for tier in [GlyphTier::Nerd, GlyphTier::Unicode] {
        for cols in [60, 80, 100, 140] {
            for rows in 17..40 {
                let s = text(&painted_in(cols, rows, &data, tier));
                assert!(
                    s.contains("alt+1 fix the boot") && s.contains("alt+3 "),
                    "{tier:?} {cols}x{rows}: the sessions\n{s}"
                );
                assert!(s.contains("Type a task"), "{tier:?} {cols}x{rows}: the first step\n{s}");
            }
        }
    }
    let s = text(&painted(80, 19, &data));
    assert!(
        s.contains("m ago") || s.contains("h ago") || s.contains("claude-"),
        "{s}"
    );
}

/// A Resume title with a variation selector (U+1F39F then U+FE0F), painted at every width from 20 to 160. The cut's
/// width is measured as a whole string, so it must agree with the per-character cut, or the padding after it underflows
/// (the startup panic in the operator's folder: a session named like this).
#[test]
fn a_resume_title_with_a_variation_selector_paints_at_every_width() {
    let mut data = realistic();
    data.sessions = Some(vec![WelcomeSession {
        id: "ticket".into(),
        title: "\u{1F39F}\u{FE0F} TICKET: Review concert ticket".into(),
        named: true,
        model: Some("claude-opus-4-1".into()),
        mtime_ms: NOW - 2 * MIN,
    }]);
    for w in 20_u16..=160 {
        for h in [14_u16, 20, 40] {
            let s = text(&painted(w, h, &data));
            if w >= 100 && h == 40 {
                assert!(s.contains("TICKET"), "the title at {w}x{h}:\n{s}");
            }
        }
    }
}

#[test]
fn nothing_panics_at_tiny_sizes() {
    for data in [placeholder(), realistic()] {
        for (w, h) in [(0, 0), (1, 1), (1, 0), (0, 1), (2, 3), (55, 2), (56, 1), (109, 1)] {
            let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
            render(&mut buf, Rect::new(0, 0, w, h), &data, &spider_box);
            let _ = height_for(w, &data);
        }
    }
}

#[test]
fn spider_gets_an_area_above_the_fallback_and_none_below() {
    let data = realistic();
    let seen = Cell::new(Rect::default());
    let spy = |_: &mut Buffer, area: Rect| seen.set(area);
    let mut buf = Buffer::empty(Rect::new(0, 0, 100, 30));
    render(&mut buf, Rect::new(0, 0, 100, 30), &data, &spy);
    let big = seen.get();
    assert!(big.width > 0 && big.height > 0, "spider area empty at 100x30: {big:?}");

    for w in [40_u16, 55] {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, 14));
        render(&mut buf, Rect::new(0, 0, w, 14), &data, &spy);
        let small = seen.get();
        assert!(
            small.width == 0 || small.height == 0,
            "spider area not empty at {w}x14: {small:?}"
        );
    }
}

#[test]
fn the_fallback_is_one_row_with_the_header() {
    let data = realistic();
    assert_eq!(height_for(40, &data), 1);
    let s = text(&painted(40, 14, &data));
    let first = s.lines().next().unwrap_or_default();
    assert!(first.starts_with("spidair v0.1.0"), "{s}");
    assert!(first.contains("/hotkeys"), "{s}");
}

#[test]
fn painted_rows_stay_within_height_for() {
    for data in [placeholder(), realistic()] {
        for (w, h) in [(120_u16, 40_u16), (100, 30), (60, 20), (56, 30)] {
            let buf = painted(w, h, &data);
            let need = height_for(w, &data);
            assert_rows_within(&buf, w, h, need);
            for tier in [GlyphTier::Unicode, GlyphTier::Ascii] {
                let buf = painted_in(w, h, &data, tier);
                assert_rows_within(&buf, w, h, height_for_with(w, &data, tier));
            }
        }
    }
}

fn assert_rows_within(buf: &Buffer, w: u16, h: u16, need: u16) {
    for y in need..h {
        let row: String = (0..w).map(|x| buf[(x, y)].symbol()).collect();
        assert!(
            row.trim().is_empty(),
            "row {y} past height_for({w}) = {need} is painted: {row:?}"
        );
    }
}

/// A figure is never cut: "mo 100%" is not "mo 10".
#[test]
fn a_narrow_screen_shows_every_figure_whole() {
    let mut data = realistic();
    let slot = |pct| {
        Some(UsageSlot {
            pct,
            resets_at_ms: Some(NOW + HOUR),
            limited: false,
        })
    };
    for (slots, figures) in [
        ([slot(0.0), slot(17.0), slot(100.0)], ["5h 0%", "wk 17%", "mo 100%"]),
        (
            [slot(100.0), slot(100.0), slot(100.0)],
            ["5h 100%", "wk 100%", "mo 100%"],
        ),
    ] {
        if let Some(usage) = &mut data.usage {
            usage.providers[0].slots = slots;
        }
        for cols in 56..100 {
            let s = text(&painted(cols, 60, &data));
            for figure in figures {
                let (name, share) = figure.split_once(' ').unwrap_or_default();
                assert!(
                    s.contains(figure) || s.contains(name) && s.contains(&format!("{share} 1h")),
                    "{figure} at {cols}:\n{s}"
                );
            }
        }
    }
}
