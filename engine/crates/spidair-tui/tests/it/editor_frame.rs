//! The editor frame: payload parsing, fitting items by rank, border lines, hit-testing and the framed editor.
//! The unit cases are ported from the `pi_agent_rust` fork's `ui/framed-editor` tests (rewritten, not copied).

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;
use serde_json::json;
use spidair_tui::editor::{
    Chrome, Edge, Editor, EditorFrame, FrameItem, FrameSegment, FrameUpdate, border_line, fit_items, parse_editor_frame,
};
use spidair_tui::{Component, Theme, Token};
use unicode_width::UnicodeWidthStr;

fn item(id: Option<&str>, rank: u8, text: &str) -> FrameItem {
    FrameItem {
        id: id.map(str::to_owned),
        rank,
        segments: vec![FrameSegment {
            text: text.to_owned(),
            token: Token::Text,
            bold: false,
        }],
    }
}

fn ids(items: &[&FrameItem]) -> Vec<Option<String>> {
    items.iter().map(|i| i.id.clone()).collect()
}

#[expect(clippy::unwrap_used, reason = "test helper: callers pass widths that draw a frame")]
fn line(items: &[FrameItem], width: u16, edge: Edge) -> String {
    border_line(items, width, edge)
        .unwrap()
        .into_iter()
        .map(|(t, _)| t)
        .collect()
}

fn set(payload: &serde_json::Value) -> EditorFrame {
    match parse_editor_frame(payload) {
        Some(FrameUpdate::Set(frame)) => frame,
        other => panic!("expected a frame, got {other:?}"),
    }
}

#[test]
fn fit_drops_highest_rank_first() {
    let items = [
        item(Some("a"), 1, "aaaa"),
        item(Some("b"), 2, "bbbb"),
        item(Some("c"), 0, "cccccccc"),
    ];
    // 4 + 3 + 4 + 3 + 8 = 22 cells; 16 forces one drop, the highest rank, keeping the order of the rest.
    assert_eq!(ids(&fit_items(&items, 16)), [Some("a".into()), Some("c".into())]);
    assert_eq!(ids(&fit_items(&items, 22)).len(), 3);
    // Rank 0 stays even when it alone is over the budget.
    assert_eq!(ids(&fit_items(&items, 0)), [Some("c".into())]);
}

#[test]
fn fit_tie_drops_the_later_item() {
    let items = [item(Some("x"), 1, "xxxx"), item(Some("y"), 1, "yyyy")];
    assert_eq!(ids(&fit_items(&items, 10)), [Some("x".into())]);
}

#[test]
fn line_width_is_exact_with_wide_text() {
    let items = [item(Some("cjk"), 1, "漢字"), item(Some("emoji"), 2, "🚀go")];
    for width in [6_u16, 7, 20, 40, 80] {
        for (edge, start, end) in [(Edge::Top, "╭─ ", "╮"), (Edge::Bottom, "╰─ ", "╯")] {
            let text = line(&items, width, edge);
            assert_eq!(text.width(), usize::from(width), "{width}: {text:?}");
            assert!(text.starts_with(start) && text.ends_with(end), "{text:?}");
        }
    }
    assert_eq!(line(&items[..1], 20, Edge::Top), format!("╭─ 漢字 {}╮", "─".repeat(11)));
    assert_eq!(
        line(&items, 20, Edge::Bottom),
        format!("╰─ 漢字 | 🚀go {}╯", "─".repeat(4))
    );
    assert_eq!(
        line(&[], 8, Edge::Bottom),
        "╰──────╯",
        "an edge without items is a plain rule"
    );
}

#[test]
fn rank_zero_over_budget_is_clipped() {
    let items = [item(Some("m"), 0, "漢字漢字"), item(None, 0, "zz")];
    // Budget 9 - 5 = 4 cells: two wide glyphs fill it exactly, the rank-0 item after them is dropped.
    assert_eq!(line(&items, 9, Edge::Top), "╭─ 漢字 ╮");
    let frame = EditorFrame {
        top: items.to_vec(),
        ..EditorFrame::default()
    };
    assert_eq!(frame.item_at(Edge::Top, 9, 4).and_then(|i| i.id.as_deref()), Some("m"));
    assert!(frame.item_at(Edge::Top, 9, 7).is_none());
}

#[test]
fn line_is_none_below_six_columns() {
    let items = [item(Some("a"), 1, "a")];
    assert!(border_line(&items, 5, Edge::Top).is_none());
    assert!(border_line(&items, 0, Edge::Bottom).is_none());
    let frame = EditorFrame {
        top: items.to_vec(),
        ..EditorFrame::default()
    };
    assert!(frame.item_at(Edge::Top, 5, 3).is_none());
}

#[test]
fn parse_clear_and_empty() {
    assert_eq!(parse_editor_frame(&json!({"clear": true})), Some(FrameUpdate::Clear));
    assert_eq!(parse_editor_frame(&json!({})), Some(FrameUpdate::Clear));
    assert_eq!(parse_editor_frame(&json!({"top": []})), Some(FrameUpdate::Clear));
    assert_eq!(
        parse_editor_frame(&json!({"top": "x"})),
        None,
        "a bad border rejects the update"
    );
    assert_eq!(parse_editor_frame(&json!({"bottom": null})), None);
    assert_eq!(
        parse_editor_frame(&json!({"top": [{"segments": [{"text": "t"}]}], "bottom": 1})),
        None
    );
    assert_eq!(parse_editor_frame(&json!("top")), None, "not an object");
    assert_eq!(
        set(&json!({"hideFooter": true})),
        EditorFrame {
            hide_footer: true,
            ..EditorFrame::default()
        }
    );
}

#[test]
fn parse_skips_bad_parts() {
    let frame = set(&json!({
        "top": [
            {"id": "ok", "rank": "high", "segments": [
                {"text": "a"},
                {"token": "x"},
                {"text": "b", "token": "accent", "bold": true},
                {"text": "c\u{1b}[1m\n", "token": "noSuchToken"}
            ]},
            {"segments": [{"text": "z"}]},
            {"id": 5, "segments": [{"text": "q"}]},
            {"id": "noseg"},
            {"segments": "nope"},
            {"segments": [{"bold": true}]}
        ],
        "bottom": [
            {"rank": 300, "segments": [{"text": "p"}]},
            {"rank": -3, "segments": [{"text": "n"}]},
            {"rank": 0, "segments": [{"text": "o"}]}
        ]
    }));
    assert_eq!(frame.top.len(), 3, "items without valid segments are skipped");
    let first = &frame.top[0];
    assert_eq!(first.id.as_deref(), Some("ok"));
    assert_eq!(first.rank, 1, "a non-number rank is 1");
    assert_eq!(first.segments.len(), 3, "a segment without text is skipped");
    assert_eq!((first.segments[0].token, first.segments[0].bold), (Token::Text, false));
    assert_eq!((first.segments[1].token, first.segments[1].bold), (Token::Accent, true));
    assert_eq!(first.segments[2].token, Token::Text, "unknown token name");
    assert_eq!(first.segments[2].text, "c[1m", "control characters are removed");
    assert_eq!(frame.top[1].id, None);
    assert_eq!(frame.top[2].id, None, "a non-string id is dropped, not the item");
    let ranks: Vec<u8> = frame.bottom.iter().map(|i| i.rank).collect();
    assert_eq!(ranks, [255, 1, 0], "clamped, negative becomes 1, 0 kept");
    assert!(!frame.hide_footer);
}

#[test]
fn parse_caps_items_segments_and_chars() {
    let items: Vec<_> = (0..33).map(|_| json!({"segments": [{"text": "i"}]})).collect();
    assert_eq!(set(&json!({"top": items})).top.len(), 32);
    let segments: Vec<_> = (0..17).map(|_| json!({"text": "s"})).collect();
    assert_eq!(set(&json!({"top": [{"segments": segments}]})).top[0].segments.len(), 16);
    let long = "é".repeat(600);
    let frame = set(&json!({"bottom": [{"segments": [{"text": long}]}]}));
    assert_eq!(frame.bottom[0].segments[0].text.chars().count(), 512);
}

#[test]
fn item_at_hits_items_only() {
    // A (rank 2) is dropped at width 10, B (rank 1) stays at columns 3..5.
    let frame = EditorFrame {
        top: vec![item(Some("a"), 2, "aaaa"), item(Some("b"), 1, "bb")],
        ..Default::default()
    };
    let at = |col| frame.item_at(Edge::Top, 10, col).and_then(|i| i.id.clone());
    for (col, want) in [
        (0, None),
        (2, None),
        (3, Some("b")),
        (4, Some("b")),
        (5, None),
        (6, None),
        (9, None),
    ] {
        assert_eq!(at(col).as_deref(), want, "column {col}");
    }
    // Both fit at width 20: A at 3..7, separator 7..10, B at 10..12; the bottom edge has no items.
    let frame = EditorFrame {
        top: vec![item(Some("a"), 1, "aaaa"), item(Some("b"), 1, "bb")],
        ..Default::default()
    };
    let at = |col| frame.item_at(Edge::Top, 20, col).and_then(|i| i.id.clone());
    for (col, want) in [
        (3, Some("a")),
        (6, Some("a")),
        (7, None),
        (10, Some("b")),
        (12, None),
        (13, None),
        (19, None),
    ] {
        assert_eq!(at(col).as_deref(), want, "column {col}");
    }
    assert!(frame.item_at(Edge::Bottom, 20, 3).is_none());
}

// ---- the framed editor ----

fn status_frame() -> EditorFrame {
    set(&json!({
        "top": [
            {"id": "model", "rank": 0, "segments": [{"text": "model-x", "token": "accent", "bold": true}]},
            {"id": "folder", "rank": 2, "segments": [{"text": "~/src/spidair"}]},
            {"id": "branch", "rank": 1, "segments": [{"text": "⎇ ", "token": "muted"}, {"text": "main"}]}
        ],
        "bottom": [
            {"id": "cost", "rank": 1, "segments": [{"text": "$0.01"}]},
            {"id": "context", "rank": 3, "segments": [{"text": "ctx 12%", "token": "warning"}]},
            {"rank": 2, "segments": [{"text": "漢字 tokens"}]}
        ]
    }))
}

fn editor(text: &str, frame: Option<EditorFrame>) -> Editor {
    let mut e = Editor::new();
    e.handle_paste(text);
    e.set_frame(frame);
    e
}

/// Renders at `width` and the editor's own height; returns the buffer, the area and the cursor.
fn render(e: &mut Editor, width: u16) -> (Buffer, Rect, Option<Position>) {
    let area = Rect::new(0, 0, width, e.height(width));
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf, &Theme::default());
    (buf, area, e.cursor(area))
}

/// The text of each row; the cell after a wide glyph is skipped.
fn rows(buf: &Buffer) -> Vec<String> {
    let a = buf.area;
    (a.y..a.bottom())
        .map(|y| {
            let mut row = String::new();
            let mut x = a.x;
            while x < a.right() {
                let symbol = buf[(x, y)].symbol();
                row.push_str(symbol);
                x += u16::try_from(symbol.width().max(1)).unwrap_or(1);
            }
            row
        })
        .collect()
}

#[test]
fn framed_editor_snapshots() {
    for width in [100, 60, 20] {
        let mut e = editor(
            "hello framed editor, with some text that wraps\nsecond line",
            Some(status_frame()),
        );
        let (buf, _, _) = render(&mut e, width);
        insta::assert_debug_snapshot!(format!("framed_{width}"), buf);
    }
}

#[test]
fn narrow_falls_back_to_the_plain_editor() {
    let mut framed = editor("hi", Some(status_frame()));
    let (buf, area, cursor) = render(&mut framed, 5);
    let mut plain = editor("hi", None);
    assert_eq!((buf.clone(), cursor), {
        let (b, _, c) = render(&mut plain, 5);
        (b, c)
    });
    assert!(
        rows(&buf).iter().all(|r| !r.contains('╭') && !r.starts_with('│')),
        "{buf:?}"
    );
    assert_eq!(
        framed.frame_item_at(area, Position::new(3, 0)),
        None,
        "nothing to click"
    );
    insta::assert_debug_snapshot!("framed_narrow_5", buf);
}

#[test]
fn borders_and_sides_are_exact() {
    let mut e = editor("text", Some(status_frame()));
    let (buf, _, _) = render(&mut e, 40);
    let rows = rows(&buf);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0], "╭─ model-x | ~/src/spidair | ⎇ main ───╮");
    assert_eq!(rows[2], "╰─ $0.01 | ctx 12% | 漢字 tokens ──────╯");
    assert_eq!(rows[1], format!("│  text{}│", " ".repeat(32)));
    let theme = Theme::default();
    let model = &buf[(3, 0)];
    assert_eq!(model.fg, theme.color(Token::Accent));
    assert!(model.modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(0, 0)].fg, theme.color(Token::Border));
    assert_eq!(
        buf[(0, 1)].fg,
        theme.color(Token::Border),
        "side glyph in the border color"
    );
}

#[test]
fn border_token_and_bash_mode_color_the_rule_not_the_items() {
    let theme = Theme::default();
    let mut e = editor("think", Some(status_frame()));
    e.set_border_token(Token::ThinkingHigh);
    let (buf, _, _) = render(&mut e, 40);
    assert_eq!(buf[(0, 0)].fg, theme.color(Token::ThinkingHigh));
    assert_eq!(buf[(39, 2)].fg, theme.color(Token::ThinkingHigh));
    assert_eq!(buf[(3, 0)].fg, theme.color(Token::Accent));
    let mut e = editor("!ls", Some(status_frame()));
    let (buf, _, _) = render(&mut e, 40);
    assert_eq!(buf[(1, 0)].fg, theme.color(Token::BashMode));
    assert_eq!(buf[(39, 1)].fg, theme.color(Token::BashMode));
    assert_eq!(buf[(3, 0)].fg, theme.color(Token::Accent));
}

#[test]
fn text_is_inset_and_cursor_follows() {
    let mut e = editor("", Some(status_frame()));
    assert_eq!(render(&mut e, 40).2, Some(Position::new(3, 1)));
    e.handle_paste("abc");
    assert_eq!(render(&mut e, 40).2, Some(Position::new(6, 1)));
    // 80 columns leave 75 for text (one kept spare for the cursor): 74 cells fit one row, 75 wrap.
    let mut e = editor(&"x".repeat(74), Some(status_frame()));
    assert_eq!(e.height(80), 3);
    assert_eq!(render(&mut e, 80).2, Some(Position::new(77, 1)));
    e.handle_paste("y");
    assert_eq!(e.height(80), 4);
    let (buf, _, cursor) = render(&mut e, 80);
    assert_eq!(cursor, Some(Position::new(4, 2)));
    assert!(rows(&buf)[2].starts_with("│  y "), "{:?}", rows(&buf)[2]);
    // Without the frame the same text is one row again.
    e.set_frame(None);
    assert_eq!(e.height(80), 3);
}

#[test]
fn framed_mode_draws_no_scroll_hints() {
    let text: Vec<String> = (1..=9).map(|i| format!("line {i}")).collect();
    let mut e = editor(&text.join("\n"), Some(status_frame()));
    e.set_max_rows(3);
    let (buf, _, cursor) = render(&mut e, 40);
    let rows = rows(&buf);
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|r| !r.contains("more")), "{rows:?}");
    assert_eq!(rows[3], format!("│  line 9{}│", " ".repeat(30)));
    assert_eq!(cursor, Some(Position::new(9, 3)));
}

#[test]
fn clearing_the_frame_restores_the_plain_editor() {
    let mut e = editor("same", Some(status_frame()));
    assert_eq!(e.frame(), Some(&status_frame()));
    render(&mut e, 30);
    e.set_frame(None);
    assert_eq!(render(&mut e, 30).0, render(&mut editor("same", None), 30).0);
    assert!(!e.hides_footer());
    assert!(e.frame().is_none());
}

#[test]
fn hides_footer_follows_the_frame() {
    let mut e = editor("", None);
    assert!(!e.hides_footer());
    e.set_frame(Some(status_frame()));
    assert!(!e.hides_footer());
    e.set_frame(Some(set(
        &json!({"top": [{"segments": [{"text": "top"}]}], "hideFooter": true}),
    )));
    assert!(e.hides_footer());
}

#[test]
fn frame_item_at_reports_border_items_only() {
    let mut e = editor("one\ntwo", Some(status_frame()));
    let area = Rect::new(2, 5, 40, e.height(40));
    assert_eq!(e.frame_item_at(area, Position::new(5, 5)), None, "not rendered yet");
    let mut buf = Buffer::empty(Rect::new(0, 0, 50, 20));
    e.render(area, &mut buf, &Theme::default());
    let at = |x, y| e.frame_item_at(area, Position::new(x, y));
    assert_eq!(at(2 + 3 + 1, 5).as_deref(), Some("model"));
    assert_eq!(at(2 + 13, 5).as_deref(), Some("folder"));
    assert_eq!(at(2 + 29, 5).as_deref(), Some("branch"));
    assert_eq!(at(2 + 11, 5), None, "separator");
    assert_eq!(at(2 + 3 + 1, 6), None, "text row");
    assert_eq!(at(2 + 4, 8).as_deref(), Some("cost"));
    assert_eq!(at(2 + 13, 8).as_deref(), Some("context"));
    assert_eq!(at(2 + 22, 8), None, "an item without id");
    assert_eq!(at(2 + 39, 8), None, "corner");
    assert_eq!(at(1, 5), None, "outside the area");
    e.set_frame(None);
    e.render(area, &mut buf, &Theme::default());
    assert_eq!(e.frame_item_at(area, Position::new(6, 5)), None, "plain editor");
}

#[test]
fn items_fill_the_border_exactly_at_five_chrome_cells() {
    // `╭─ ` + 15 cells of items + ` ╮` is 20 cells: the items fit with no rule cell left.
    let items = [item(Some("a"), 1, "aaaaaaaaaaaaaaa")];
    assert_eq!(line(&items, 20, Edge::Top), "╭─ aaaaaaaaaaaaaaa ╮");
    assert_eq!(line(&items, 20, Edge::Bottom), "╰─ aaaaaaaaaaaaaaa ╯");
}

#[test]
fn hint_sits_after_the_items_before_the_corner() {
    let hint = FrameSegment {
        text: " scrolled up · ctrl+end ".to_owned(),
        token: Token::Accent,
        bold: false,
    };
    let frame = EditorFrame {
        top: vec![item(Some("model"), 1, "model-x")],
        hint: Some(hint.clone()),
        ..EditorFrame::default()
    };
    let runs = frame.border_runs(Edge::Top, 40).unwrap_or_default();
    let text: String = runs.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(text.width(), 40, "{text:?}");
    assert_eq!(text, format!("╭─ model-x {} scrolled up · ctrl+end ─╮", "─".repeat(3)));
    let hinted = runs.iter().find(|(_, seg)| seg.is_some_and(|s| s.text == hint.text));
    assert_eq!(hinted.and_then(|(_, seg)| *seg).map(|s| s.token), Some(Token::Accent));
    // Too narrow for the hint: the items get the width, no hint.
    let narrow = frame.border_runs(Edge::Top, 20).unwrap_or_default();
    let text: String = narrow.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(text, format!("╭─ model-x {}╮", "─".repeat(8)));
    // The hint is on the top border only.
    let bottom: String = frame
        .border_runs(Edge::Bottom, 40)
        .unwrap_or_default()
        .iter()
        .map(|(t, _)| t.as_str())
        .collect();
    assert_eq!(bottom, format!("╰{}╯", "─".repeat(38)), "no items: a plain rule");
}

#[test]
fn ascii_chrome_draws_plus_dash_and_bar() {
    let mut e = editor(
        "text",
        Some(EditorFrame {
            chrome: Chrome::Ascii,
            ..status_frame()
        }),
    );
    let (buf, _, _) = render(&mut e, 40);
    let rows = rows(&buf);
    assert_eq!(rows[0], "+- model-x | ~/src/spidair | ⎇ main ---+");
    assert_eq!(rows[1], format!("|  text{}|", " ".repeat(32)));
    assert_eq!(rows[2], "+- $0.01 | ctx 12% | 漢字 tokens ------+");
}

#[test]
fn the_hint_is_drawn_on_the_top_border_of_the_editor() {
    let hint = FrameSegment {
        text: " ctrl+c again to quit · prompt kept ".to_owned(),
        token: Token::Warning,
        bold: false,
    };
    let mut e = editor(
        "text",
        Some(EditorFrame {
            hint: Some(hint),
            ..status_frame()
        }),
    );
    let (buf, _, _) = render(&mut e, 80);
    let rows = rows(&buf);
    assert!(
        rows[0].ends_with(" ctrl+c again to quit · prompt kept ─╮"),
        "{:?}",
        rows[0]
    );
    assert_eq!(rows[0].width(), 80);
    let hint_width = u16::try_from(" ctrl+c again to quit · prompt kept ".width()).unwrap_or(0);
    let first = 80 - 2 - hint_width;
    assert_eq!(buf[(first + 1, 0)].fg, Theme::default().color(Token::Warning));
}

#[test]
fn nerd_chrome_puts_the_nerd_chevron_between_the_items() {
    let mut e = editor(
        "text",
        Some(EditorFrame {
            chrome: Chrome::Nerd,
            ..status_frame()
        }),
    );
    let (buf, _, _) = render(&mut e, 40);
    // nf-md-chevron_right U+F0142 between the items.
    assert_eq!(
        rows(&buf)[0],
        "╭─ model-x \u{F0142} ~/src/spidair \u{F0142} ⎇ main ───╮"
    );
}

#[test]
fn a_click_on_the_hint_is_a_click_on_its_own_cells_only() {
    // At 40 columns the 24 cells of the hint are the columns 14 to 37: one rule cell and the corner follow.
    let mut e = editor(
        "text",
        Some(EditorFrame {
            top: vec![item(Some("model"), 1, "model-x")],
            hint: Some(FrameSegment {
                text: " ↓ new below · ctrl+end ".to_owned(),
                token: Token::Text,
                bold: false,
            }),
            ..EditorFrame::default()
        }),
    );
    let area = Rect::new(2, 5, 40, e.height(40));
    let mut buf = Buffer::empty(Rect::new(0, 0, 50, 20));
    e.render(area, &mut buf, &Theme::default());
    let on_hint = |y: u16| -> Vec<u16> {
        (0..50)
            .filter(|x| e.frame_hint_at(area, Position::new(*x, y)))
            .collect()
    };
    assert_eq!(on_hint(5), (16..40).collect::<Vec<u16>>());
    assert_eq!(on_hint(6), Vec::<u16>::new(), "the text row under it");
}

/// Items of rank 0 are never dropped: a second one is drawn as soon as one cell of it fits after the separator.
#[test]
fn a_separator_is_drawn_only_with_room_for_the_item_after_it() {
    let items = [item(Some("a"), 0, "aaaa"), item(Some("b"), 0, "bb")];
    assert_eq!(line(&items, 14, Edge::Top), "╭─ aaaa | bb ╮");
    assert_eq!(line(&items, 13, Edge::Top), "╭─ aaaa | b ╮");
    assert_eq!(line(&items, 12, Edge::Top), "╭─ aaaa ───╮");
}

#[test]
fn a_segment_without_room_leaves_no_empty_run() {
    let mut wide = item(Some("a"), 0, "aaaa");
    wide.segments.extend(item(None, 0, "bb").segments);
    let items = [wide];
    let runs = border_line(&items, 9, Edge::Top).unwrap_or_default();
    let texts: Vec<&str> = runs.iter().map(|(text, _)| text.as_str()).collect();
    assert_eq!(texts, ["╭─ ", "aaaa", " ╮"]);
}
