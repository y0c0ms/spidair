use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::*;
use crate::overlay::{Overlay, draw};
use crate::prompt_frame::icons::{IconMode, glyphs};

fn window(label: &str, percent: u8, reset: Option<&str>, detail: Option<&str>) -> UsageRow {
    UsageRow {
        label: label.into(),
        percent,
        reset: reset.map(Into::into),
        detail: detail.map(Into::into),
    }
}

fn providers() -> Vec<UsageProvider> {
    vec![
        UsageProvider {
            label: "Anthropic".into(),
            balance: Some("Extra usage: $3.50 / $50.00".into()),
            windows: vec![
                window("5h window", 42, Some("2h 14m"), None),
                window("7d window", 78, Some("3d 6h"), None),
            ],
            ..UsageProvider::default()
        },
        UsageProvider {
            label: "OpenCode Go".into(),
            cached: Some("5m ago".into()),
            windows: vec![window("Weekly", 96, Some("2d 1h"), Some("rate-limited"))],
            note: Some("a note".into()),
            refresh_error: Some("HTTP 503".into()),
            ..UsageProvider::default()
        },
        UsageProvider {
            label: "Google Antigravity".into(),
            windows: vec![
                window("Gemini", 80, Some("2h"), None),
                window("gemini-3-pro-high-thinking-preview", 100, None, Some("12/12")),
                window("gemini-3-flash", 0, Some("<1m"), None),
            ],
            ..UsageProvider::default()
        },
        UsageProvider {
            label: "Anthropic API".into(),
            error: Some("HTTP 401 (unauthorized / expired token): run /login anthropic-api".into()),
            ..UsageProvider::default()
        },
    ]
}

/// The popup drawn over a `width` x `height` screen.
fn screen(panel: &mut Overlay, width: u16, height: u16) -> Vec<String> {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    draw(
        panel,
        area,
        &mut buf,
        &Theme::default(),
        None,
        glyphs(IconMode::Unicode),
    );
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

fn popup(ascii: bool) -> Overlay {
    Overlay::Usage(UsagePanel::new(providers(), ascii))
}

fn press(panel: &mut Overlay, code: KeyCode) {
    panel.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// Every word of `providers` is on a screen with room for it, at a wide and a narrow size, and nothing says scroll.
#[test]
fn everything_is_shown_without_scrolling_where_it_fits() {
    for (width, height) in [(100, 40), (60, 40), (40, 50)] {
        let rows = screen(&mut popup(false), width, height);
        let text = rows
            .iter()
            .flat_map(|row| row.split_whitespace())
            .collect::<Vec<_>>()
            .join(" ");
        for said in [
            "Provider Usage",
            "Anthropic",
            "$3.50",
            "5h window",
            "42%",
            "2h 14m",
            "78%",
            "cached 5m ago",
            "96%",
            "rate-limited",
            "a note",
            "live refresh failed: HTTP 503",
            "gemini-3-pro-high-thinking-preview",
            "100%",
            "12/12",
            "gemini-3-flash",
            "<1m",
            "✕ HTTP 401",
            "anthropic-api",
            "esc close",
        ] {
            assert!(text.contains(said), "{width}x{height}: {said:?} in {rows:#?}");
        }
        assert!(!text.contains("scroll"), "{width}x{height}: {rows:#?}");
        // Nothing runs into the frame's right side.
        assert!(
            rows.iter()
                .filter(|row| row.contains('│'))
                .all(|row| row.trim_end().ends_with(" │")),
            "{width}x{height}: {rows:#?}"
        );
    }
}

/// A screen too low for it says so, and keys and the wheel reach the last row and back, no further.
#[test]
fn a_low_screen_scrolls_by_keys_and_wheel() {
    let mut panel = popup(false);
    let first = screen(&mut panel, 60, 14).join("\n");
    assert!(first.contains("↑↓ / wheel scroll") && first.contains("1-8/"), "{first}");
    assert!(!first.contains("/login"), "{first}");
    press(&mut panel, KeyCode::End);
    let last = screen(&mut panel, 60, 14).join("\n");
    assert!(last.contains("anthropic-api") && !last.contains("$3.50"), "{last}");
    press(&mut panel, KeyCode::Down);
    assert_eq!(screen(&mut panel, 60, 14).join("\n"), last, "the end is the end");
    press(&mut panel, KeyCode::PageUp);
    press(&mut panel, KeyCode::Home);
    assert_eq!(screen(&mut panel, 60, 14).join("\n"), first);
    let notch = |kind| MouseEvent {
        kind,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    };
    panel.handle_mouse(notch(MouseEventKind::ScrollDown));
    assert!(screen(&mut panel, 60, 14).join("\n").contains("4-11/"));
    panel.handle_mouse(notch(MouseEventKind::ScrollUp));
    assert_eq!(screen(&mut panel, 60, 14).join("\n"), first);
    press(&mut panel, KeyCode::Down);
    press(&mut panel, KeyCode::Up);
    assert_eq!(screen(&mut panel, 60, 14).join("\n"), first);
}

#[test]
fn esc_enter_and_q_close_and_other_keys_do_not() {
    for code in [KeyCode::Esc, KeyCode::Enter, KeyCode::Char('q')] {
        let mut panel = popup(false);
        press(&mut panel, KeyCode::Char('x'));
        assert_eq!(panel.take_outcome(), None);
        press(&mut panel, code);
        assert_eq!(panel.take_outcome(), Some(PanelOutcome::Close), "{code:?}");
    }
}

/// The ascii glyph set: the popup and its frame have no other character, also when it scrolls.
#[test]
fn the_ascii_popup_is_all_ascii() {
    for height in [40, 14] {
        let rows = screen(&mut popup(true), 100, height);
        assert!(rows.iter().all(|row| row.is_ascii()), "{rows:#?}");
        assert!(
            rows.iter().any(|row| row.contains("==") && row.contains("--")),
            "{rows:#?}"
        );
    }
}

/// The popup's body alone, `width` x `height`, in the ascii set so the two halves of a bar differ.
fn body(providers: Vec<UsageProvider>, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    UsagePanel::new(providers, true).render(area, &mut buf, &Theme::default());
    buf
}

fn lines(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The rows under the heading of one provider that has `windows`.
fn window_rows(windows: Vec<UsageRow>, width: u16) -> Vec<String> {
    let provider = UsageProvider {
        label: "P".into(),
        windows,
        ..UsageProvider::default()
    };
    let mut rows = lines(&body(vec![provider], width, 10));
    rows.remove(0);
    while rows.last().is_some_and(String::is_empty) {
        rows.pop();
    }
    rows
}

/// The bar takes what the label and the figures leave, and the labels line up.
#[test]
fn the_bar_fills_the_columns_the_label_and_figures_leave() {
    let two = |reset| vec![window("abcdefgh", 42, reset, None), window("ab", 42, reset, None)];
    assert_eq!(
        window_rows(two(None), 30),
        ["  abcdefgh  =====--------  42%", "  ab        =====--------  42%"]
    );
    assert_eq!(
        window_rows(two(Some("2h 14m")), 30),
        ["  abcdefgh  ==---  42%  2h 14m", "  ab        ==---  42%  2h 14m"]
    );
    // Never longer than 30 columns.
    assert_eq!(
        window_rows(vec![window("abcdefgh", 100, None, None)], 100),
        [format!("  abcdefgh  {} 100%", "=".repeat(30))]
    );
}

/// Under five columns for the bar, the label takes a row of its own.
#[test]
fn a_narrow_popup_puts_the_label_above_its_bar() {
    let one = || vec![window("abcdefgh", 42, Some("1h"), None)];
    assert_eq!(window_rows(one(), 26), ["  abcdefgh  ==---  42%  1h"]);
    assert_eq!(window_rows(one(), 25), ["  abcdefgh", "    =====-------  42%  1h"]);
}

#[test]
fn a_detail_stands_beside_its_window_where_a_bar_still_fits() {
    let one = |reset| vec![window("abcdefgh", 42, reset, Some("d/d"))];
    assert_eq!(window_rows(one(Some("1h")), 31), ["  abcdefgh  ==---  42%  1h  d/d"]);
    assert_eq!(
        window_rows(one(Some("1h")), 30),
        ["  abcdefgh  ====-----  42%  1h", "    d/d"]
    );
    assert_eq!(window_rows(one(None), 40), ["  abcdefgh  ========----------  42%  d/d"]);
}

/// A label takes at most two fifths of the width; a longer one stands alone, with its bar under the others'.
#[test]
fn a_long_label_stands_above_its_bar() {
    let (fits, long) = ("a".repeat(24), "b".repeat(25));
    let bar = format!("{}{}  42%", "=".repeat(11), "-".repeat(16));
    assert_eq!(
        window_rows(vec![window(&fits, 42, None, None), window(&long, 42, None, None)], 60),
        [
            format!("  {fits}  {bar}"),
            format!("  {long}"),
            format!("{}{bar}", " ".repeat(28)),
        ]
    );
}

/// Accent below 70%, warning from 70%, error from 90%; only "rate-limited" is an error among the details.
#[test]
fn the_colour_follows_the_level() {
    let colour = |percent, detail: &str| {
        let provider = UsageProvider {
            label: "P".into(),
            windows: vec![window("w", percent, None, Some(detail))],
            ..UsageProvider::default()
        };
        let buf = body(vec![provider], 60, 3);
        let row = &lines(&buf)[1];
        let fg = |what: &str| buf[(u16::try_from(row.find(what).expect("shown")).expect("column"), 1)].fg;
        (fg("%"), fg(detail))
    };
    let theme = Theme::default();
    let of = |token| theme.fg(token).fg.expect("a colour");
    for (percent, token) in [
        (69, Token::Accent),
        (70, Token::Warning),
        (89, Token::Warning),
        (90, Token::Error),
    ] {
        assert_eq!(colour(percent, "3/50 rem"), (of(token), of(Token::Muted)), "{percent}");
    }
    assert_eq!(colour(1, "rate-limited").1, of(Token::Error));
}

/// A blank row between providers, none before the first, and none at all where they would not fit.
#[test]
fn providers_are_spaced_where_there_is_room() {
    let two = || {
        ["A", "B"]
            .map(|label| UsageProvider {
                label: label.into(),
                cached: (label == "B").then(|| "5m ago".into()),
                note: Some("n".into()),
                ..UsageProvider::default()
            })
            .to_vec()
    };
    let first = format!("- A {}", "-".repeat(36));
    let second = format!("- B {} cached 5m ago", "-".repeat(22));
    let (first, second) = (first.as_str(), second.as_str());
    assert_eq!(lines(&body(two(), 40, 5)), [first, "  n", "", second, "  n"]);
    assert_eq!(lines(&body(two(), 40, 4)), [first, "  n", second, "  n"]);
    assert_eq!(UsagePanel::new(two(), true).height(40), 5);
}

#[test]
fn the_popup_is_centred_in_its_area() {
    let provider = UsageProvider {
        label: "P".into(),
        note: Some("n".into()),
        ..UsageProvider::default()
    };
    let popup = Overlay::Usage(UsagePanel::new(vec![provider], false));
    assert_eq!(
        crate::overlay::frame_rect(&popup, Rect::new(3, 2, 101, 41)),
        Rect::new(11, 18, 84, 8)
    );
}

#[test]
fn the_unicode_popup_has_the_rounded_frame() {
    assert!(screen(&mut popup(false), 60, 40).join("\n").contains('╭'));
}

/// Each scrolling key moves by its own step, and the wheel by the setting's.
#[test]
fn arrows_move_a_row_pages_a_screen_and_the_wheel_its_setting() {
    let mut panel = popup(false);
    let at = |panel: &mut Overlay| screen(panel, 60, 14).join("\n");
    at(&mut panel);
    press(&mut panel, KeyCode::Down);
    assert!(at(&mut panel).contains(" 2-9/"));
    press(&mut panel, KeyCode::Up);
    press(&mut panel, KeyCode::PageDown);
    assert!(at(&mut panel).contains(" 9-16/"));
    press(&mut panel, KeyCode::PageUp);
    assert!(at(&mut panel).contains(" 1-8/"));
    if let Overlay::Usage(usage) = &mut panel {
        usage.set_wheel(Wheel { lines: 3, rows: 5 });
    }
    panel.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 0,
        row: 0,
        modifiers: KeyModifiers::NONE,
    });
    assert!(at(&mut panel).contains(" 6-13/"));
}

#[test]
fn q_with_a_modifier_does_not_close() {
    let mut panel = popup(false);
    panel.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert_eq!(panel.take_outcome(), None);
}

/// A screen with no room for the body still says how far it was scrolled, cut to what the title leaves.
#[test]
fn a_frame_without_a_body_keeps_the_title_whole() {
    let mut panel = popup(false);
    screen(&mut panel, 60, 14);
    for (width, title) in [(24, "│ Provider Usage  1-8… │"), (26, "│ Provider Usage  1-8/")] {
        let rows = screen(&mut panel, width, 5);
        assert!(rows[1].starts_with(title), "{width}: {rows:#?}");
    }
}
