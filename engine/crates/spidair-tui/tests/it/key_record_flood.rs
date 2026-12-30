//! The key records of a 64 KB paste written without markers (`ConPTY` sends each character as a press and a release), applied to
//! the app one record at a time: what the reader hands on when a read holds no line end. Timing: `cargo test -p spidair-tui
//! --test it --release -- --ignored --nocapture key_records_of_a_64_kb_paste`.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use spidair_tui::Theme;
use spidair_tui::app::App;

/// The key presses and releases of `text` as `ConPTY` sends them: a character is one press and one release, a line feed is
/// an Enter key with Control set.
fn conpty_records(text: &str) -> Vec<Event> {
    let mut records = Vec::with_capacity(text.len() * 2);
    for c in text.chars() {
        let (code, modifiers) = if c == '\n' {
            (KeyCode::Enter, KeyModifiers::CONTROL)
        } else {
            (KeyCode::Char(c), KeyModifiers::NONE)
        };
        for kind in [KeyEventKind::Press, KeyEventKind::Release] {
            records.push(Event::Key(KeyEvent::new_with_kind(code, modifiers, kind)));
        }
    }
    records
}

#[test]
#[ignore = "timing; run with --release"]
fn key_records_of_a_64_kb_paste_are_applied_in_seconds() {
    apply_records(64 * 1024 - 9);
}

#[test]
#[ignore = "timing; run with --release"]
fn key_records_of_a_16_kb_paste_scale_probe() {
    apply_records(16 * 1024 - 9);
}

fn apply_records(xs: usize) {
    let payload = format!("{}\nline two", "x".repeat(xs));
    let records = conpty_records(&payload);
    let records_len = records.len();
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let started = Instant::now();
    for record in records {
        app.handle_terminal(record, now);
    }
    let took = started.elapsed();
    println!(
        "applied {} key records one at a time: {} us",
        records_len,
        took.as_micros()
    );
    assert!(took < Duration::from_secs(10), "seconds, not more: {took:?}");
    assert_eq!(app.editor_mut().text(), payload);
}

#[test]
fn a_64_kb_paste_is_applied_as_one_editor_buffer_in_milliseconds() {
    let payload = format!("{}\nline two", "x".repeat(64 * 1024 - 9));
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    let started = Instant::now();
    app.handle_terminal(Event::Paste(payload.clone()), now);
    let took = started.elapsed();
    println!("applied a 64 KB paste as one event: {} us", took.as_micros());
    assert!(took < Duration::from_secs(1), "milliseconds, not seconds: {took:?}");
    let shown = app.editor_mut().text();
    assert!(
        shown.len() < 1024,
        "the editor holds the marker, not the text: {} bytes",
        shown.len()
    );
    assert!(shown.contains(&format!("{} chars]", payload.len())), "shown: {shown:?}");
}
