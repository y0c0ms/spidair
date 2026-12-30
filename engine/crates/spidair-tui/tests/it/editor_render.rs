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
