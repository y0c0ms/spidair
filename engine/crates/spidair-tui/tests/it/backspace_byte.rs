//! The byte `0x08`, which terminals that send it for Backspace deliver as Ctrl+H (#94).

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use spidair_tui::Theme;
use spidair_tui::app::App;

fn send(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
}

#[test]
fn ctrl_h_deletes_the_character_before_the_cursor() {
    let mut app = App::new(Theme::default());
    for c in "abc 123".chars() {
        send(&mut app, KeyCode::Char(c), KeyModifiers::NONE);
    }
    send(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(app.editor_mut().text(), "abc 12");
    // Only that chord: ctrl+shift+h and a plain h are not it. (ctrl+alt is AltGr on Windows, which types its letter.)
    send(
        &mut app,
        KeyCode::Char('h'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT,
    );
    send(&mut app, KeyCode::Char('h'), KeyModifiers::NONE);
    assert_eq!(app.editor_mut().text(), "abc 12h");
}

#[test]
fn ctrl_h_deletes_in_the_find_bar_too() {
    let mut app = App::new(Theme::default());
    send(&mut app, KeyCode::Char('f'), KeyModifiers::CONTROL);
    send(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
    send(&mut app, KeyCode::Char('b'), KeyModifiers::NONE);
    send(&mut app, KeyCode::Char('h'), KeyModifiers::CONTROL);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).expect("terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    let top: String = (0..60).map(|x| buf[(x, 0)].symbol()).collect();
    assert!(top.contains("? a ") && !top.contains("ab"), "{top}");
}
