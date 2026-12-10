//! Keystroke cost: `eb cargo test --release -p spidair-tui --test editor_perf -- --ignored --nocapture`.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use spidair_tui::editor::Editor;
use spidair_tui::{Component, Theme};

#[test]
#[ignore = "timing; run with --release"]
fn key_and_render_on_200_lines() {
    let line = "the quick brown fox jumps over the lazy dog, 世界 and some more words to wrap here";
    let text: Vec<&str> = std::iter::repeat_n(line, 200).collect();
    let mut e = Editor::new();
    e.set_text(&text.join("\n"));
    e.set_max_rows(15);
    let theme = Theme::default();
    let keys = [
        KeyCode::Char('x'),
        KeyCode::Char(' '),
        KeyCode::Up,
        KeyCode::Left,
        KeyCode::Backspace,
    ];
    let start = Instant::now();
    for i in 0..1000 {
        e.handle_key(KeyEvent::new(keys[i % keys.len()], KeyModifiers::NONE));
        let area = Rect::new(0, 0, 100, e.height(100));
        let mut buf = Buffer::empty(area);
        e.render(area, &mut buf, &theme);
    }
    let per_key = start.elapsed() / 1000;
    println!("editor key+render on 200 lines: {per_key:?} per key");
    assert!(per_key.as_micros() < 1000, "{per_key:?} per key");
}
