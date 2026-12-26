//! Snapshots of the rendered editor: borders, wrapping, scrolling indicators, bash mode, border token.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use spidair_tui::editor::Editor;
use spidair_tui::{Component, Theme, Token};

fn editor(text: &str) -> Editor {
    let mut e = Editor::new();
    e.handle_paste(text);
    e
}

/// Renders into an area of `width` and the editor's own height; returns the buffer and the cursor.
fn render(e: &mut Editor, width: u16) -> (Buffer, Option<Position>) {
    let area = Rect::new(0, 0, width, e.height(width));
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf, &Theme::default());
    (buf, e.cursor(area))
}

#[test]
fn empty() {
    let (buf, cursor) = render(&mut Editor::new(), 20);
    assert_eq!(cursor, Some(Position::new(0, 1)));
    insta::assert_debug_snapshot!(buf);
}

#[test]
fn wrapped_multi_line() {
    let (buf, cursor) = render(&mut editor("hello wide 世界 world, wrapping here\nsecond line"), 16);
    assert_eq!(cursor, Some(Position::new(11, 4)));
    insta::assert_debug_snapshot!(buf);
}

#[test]
fn scrolled_with_indicators() {
    let text: Vec<String> = (1..=9).map(|i| format!("line {i}")).collect();
    let mut e = editor(&text.join("\n"));
    e.set_max_rows(4);
    let (buf, cursor) = render(&mut e, 24);
    assert_eq!(cursor, Some(Position::new(6, 4)));
    insta::assert_debug_snapshot!("scrolled_bottom", buf);
    for _ in 0..6 {
        e.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    }
    let (buf, cursor) = render(&mut e, 24);
    assert_eq!(cursor, Some(Position::new(6, 1)));
    insta::assert_debug_snapshot!("scrolled_middle", buf);
}

#[test]
fn bash_mode_and_border_token() {
    let mut e = editor("!ls -la");
    e.set_border_token(Token::ThinkingHigh);
    let (buf, _) = render(&mut e, 12);
    insta::assert_debug_snapshot!("bash_mode", buf);
    let mut e = editor("think");
    e.set_border_token(Token::ThinkingHigh);
    let (buf, _) = render(&mut e, 12);
    assert_eq!(buf[(0, 0)].fg, Theme::default().color(Token::ThinkingHigh));
}

#[test]
fn tiny_areas_draw_nothing() {
    let mut e = editor("text");
    let area = Rect::new(0, 0, 10, 2);
    let mut buf = Buffer::empty(area);
    e.render(area, &mut buf, &Theme::default());
    assert_eq!(e.cursor(area), None);
    assert_eq!(buf, Buffer::empty(area));
}

/// The rows of `buf` as text, trailing blanks trimmed.
fn rows(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| {
            let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// An editor over the lines `l1` to `l{count}`, the cursor at the end, with at most `max_rows` text rows.
fn numbered(count: usize, max_rows: u16) -> Editor {
    let text: Vec<String> = (1..=count).map(|i| format!("l{i}")).collect();
    let mut e = editor(&text.join("\n"));
    e.set_max_rows(max_rows);
    e
}

fn press(e: &mut Editor, code: KeyCode, times: usize) {
    for _ in 0..times {
        e.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
}

#[test]
fn the_window_scrolls_just_far_enough_to_show_the_cursor() {
    let mut e = numbered(10, 3);
    press(&mut e, KeyCode::Up, 9);
    assert_eq!(rows(&render(&mut e, 24).0)[1..4], ["l1", "l2", "l3"]);
    press(&mut e, KeyCode::Down, 4);
    let (buf, cursor) = render(&mut e, 24);
    assert_eq!(rows(&buf)[1..4], ["l3", "l4", "l5"]);
    assert_eq!(cursor, Some(Position::new(2, 3)));
}

#[test]
fn a_window_that_grows_is_filled_with_the_lines_above() {
    let mut e = numbered(10, 3);
    render(&mut e, 24);
    press(&mut e, KeyCode::Up, 2);
    render(&mut e, 24);
    e.set_max_rows(8);
    let (buf, cursor) = render(&mut e, 24);
    assert_eq!(rows(&buf)[1..9], ["l3", "l4", "l5", "l6", "l7", "l8", "l9", "l10"]);
    assert_eq!(cursor, Some(Position::new(2, 6)));
}

#[test]
fn an_area_lower_than_the_text_keeps_its_borders_and_the_cursor() {
    let mut e = numbered(5, 10);
    let area = Rect::new(0, 0, 14, 4);
    let mut buf = Buffer::empty(Rect::new(0, 0, 14, 8));
    e.render(area, &mut buf, &Theme::default());
    assert_eq!(
        rows(&buf),
        ["── ↑ 3 more ──", "l4", "l5", "──────────────", "", "", "", ""]
    );
    assert_eq!(e.cursor(area), Some(Position::new(2, 2)));
}

#[test]
fn two_columns_are_enough_and_the_cursor_stays_in_them() {
    let mut e = editor("中");
    let (buf, cursor) = render(&mut e, 2);
    assert_eq!(buf[(0, 1)].symbol(), "中");
    assert_eq!(cursor, Some(Position::new(1, 1)));
}

/// ` ↑ 1 more ` is ten cells: with one rule cell on each side it needs twelve.
#[test]
fn the_scroll_label_loses_its_rules_when_there_is_no_room_for_both() {
    let mut e = numbered(3, 2);
    assert_eq!(rows(&render(&mut e, 12).0)[0], "─ ↑ 1 more ─");
    assert_eq!(rows(&render(&mut e, 11).0)[0], " ↑ 1 more");
    assert_eq!(rows(&render(&mut e, 7).0)[0], " ↑ 1 mo");
}

/// The text of row `y` drawn in the accent colour.
fn accented(buf: &Buffer, y: u16) -> String {
    let accent = Theme::default().color(Token::Accent);
    (0..buf.area.width)
        .filter(|x| buf[(*x, y)].fg == accent)
        .map(|x| buf[(x, y)].symbol())
        .collect()
}

#[test]
fn the_command_mark_colours_its_bytes_and_no_other_line() {
    let mut e = editor("/plan go\nother text");
    e.set_command_mark(Some(0..5));
    let (buf, _) = render(&mut e, 20);
    assert_eq!((accented(&buf, 1).as_str(), accented(&buf, 2).as_str()), ("/plan", ""));

    let mut e = editor("first\n/go now");
    e.set_command_mark(Some(6..9));
    let (buf, _) = render(&mut e, 20);
    assert_eq!((accented(&buf, 1).as_str(), accented(&buf, 2).as_str()), ("", "/go"));
}

#[test]
fn the_command_mark_follows_its_text_onto_a_wrapped_row() {
    let mut e = editor("hello world /go on");
    e.set_command_mark(Some(12..15));
    let (buf, _) = render(&mut e, 12);
    assert_eq!(rows(&buf)[1..3], ["hello world", "/go on"]);
    assert_eq!((accented(&buf, 1).as_str(), accented(&buf, 2).as_str()), ("", "/go"));
}
