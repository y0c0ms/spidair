//! Ctrl+V and an empty paste put the clipboard's image into the prompt as its file's path; the send carries the path
//! as the text. The clipboard is a fake reader, as the tools would answer it.

#![expect(
    clippy::expect_used,
    reason = "test code: a failed setup should panic with its message"
)]

use std::io;
use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand};
use spidair_tui::clipboard_image::ClipboardImage;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfake-screenshot";

fn screenshot_image() -> ClipboardImage {
    ClipboardImage {
        bytes: PNG.to_vec(),
        mime: "image/png".into(),
    }
}

fn broken_reader() -> io::Result<Option<ClipboardImage>> {
    Err(io::Error::other("wl-paste: not found"))
}

fn app(read: fn() -> io::Result<Option<ClipboardImage>>) -> App {
    App::new(Theme::default()).with_clipboard_image_reader(read)
}

fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(100, 24)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..24)
        .map(|y| {
            (0..100)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn ctrl_v(app: &mut App, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL)),
        now,
    )
}

fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)), now);
    }
}

/// The path the prompt's text names after `prefix`: the file exists and holds the screenshot.
fn pasted_path(command: &AppCommand, prefix: &str) -> PathBuf {
    let AppCommand::Prompt(text) = command else {
        panic!("a prompt was sent: {command:?}")
    };
    let path = PathBuf::from(
        text.strip_prefix(prefix)
            .expect("the prompt starts with the typed text")
            .trim_start(),
    );
    assert!(path.is_absolute(), "the pasted text is a file path: {}", path.display());
    assert_eq!(std::fs::read(&path).expect("the image file exists"), PNG);
    path
}

#[test]
fn ctrl_v_with_an_image_puts_its_file_into_the_prompt_and_the_send_names_it() {
    let mut app = app(|| Ok(Some(screenshot_image())));
    let now = Instant::now();
    type_text(&mut app, "what is wrong here ", now);
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    let shown = screen(&mut app);
    assert!(shown.contains("[image #1]"), "the marker shows in the prompt: {shown}");
    assert!(
        !shown.contains("spidair-clipboard-"),
        "the file's path is behind the marker: {shown}"
    );
    let command = app
        .handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now)
        .expect("Enter sends the prompt");
    let path = pasted_path(&command, "what is wrong here ");
    std::fs::remove_file(path).ok();
}

#[test]
fn an_image_typed_straight_after_its_marker_keeps_its_path_a_word() {
    let mut app = app(|| Ok(Some(screenshot_image())));
    let now = Instant::now();
    assert_eq!(ctrl_v(&mut app, now), None, "the paste is the app's: nothing is sent");
    type_text(&mut app, "what is this", now);
    let command = app
        .handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now)
        .expect("Enter sends the prompt");
    let AppCommand::Prompt(text) = &command else {
        panic!("a prompt was sent: {command:?}")
    };
    let (path, question) = text.split_once(' ').expect("the path and the question are two words");
    assert_eq!(
        question, "what is this",
        "the question is not glued to the path: {text}"
    );
    assert!(std::fs::read(path).expect("the image file exists") == PNG);
    std::fs::remove_file(path).ok();
}

#[test]
fn an_empty_paste_reads_the_clipboard_image_too() {
    let mut app = app(|| Ok(Some(screenshot_image())));
    let now = Instant::now();
    assert_eq!(app.handle_terminal(Event::Paste(String::new()), now), None);
    let command = app
        .handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now)
        .expect("Enter sends the prompt");
    let path = pasted_path(&command, "");
    std::fs::remove_file(path).ok();
}

#[test]
fn an_empty_clipboard_and_a_missing_reader_say_so() {
    let now = Instant::now();
    let mut none = app(|| Ok(None));
    assert_eq!(ctrl_v(&mut none, now), None);
    assert!(screen(&mut none).contains("No image on the clipboard"));

    let mut broken = app(broken_reader);
    assert_eq!(ctrl_v(&mut broken, now), None);
    let shown = screen(&mut broken);
    assert!(
        shown.contains("Clipboard image unavailable: wl-paste: not found"),
        "{shown}"
    );
}

#[test]
fn each_clipboard_image_gets_its_own_marker_and_the_send_names_both_files() {
    let mut app = app(|| Ok(Some(screenshot_image())));
    let now = Instant::now();
    ctrl_v(&mut app, now);
    type_text(&mut app, " and ", now);
    ctrl_v(&mut app, now);
    let shown = screen(&mut app);
    assert!(shown.contains("[image #1] and [image #2]"), "{shown}");
    let command = app
        .handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now)
        .expect("Enter sends the prompt");
    let AppCommand::Prompt(text) = &command else {
        panic!("a prompt was sent: {command:?}")
    };
    let paths: Vec<PathBuf> = text.split(" and ").map(PathBuf::from).collect();
    assert_eq!(paths.len(), 2, "{text}");
    for path in &paths {
        assert_eq!(std::fs::read(path).expect("the image file exists"), PNG);
        std::fs::remove_file(path).ok();
    }
}

#[test]
fn deleting_the_marker_drops_its_image_from_the_send() {
    let mut app = app(|| Ok(Some(screenshot_image())));
    let now = Instant::now();
    type_text(&mut app, "what is wrong here ", now);
    ctrl_v(&mut app, now);
    app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)), now);
    let command = app
        .handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), now)
        .expect("Enter sends the prompt");
    let AppCommand::Prompt(text) = command else {
        panic!("a prompt was sent: {command:?}")
    };
    assert_eq!(text, "what is wrong here", "the image went with its marker");
}
