//! The Files tab's `+ pin` button through the app's mouse and key routing: a fresh tab pins the session folder and the
//! button is normal, and a folder pinned already has a dim button whose press says `already pinned` and adds nothing.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use spidair_types::{AgentEvent, Message, UserMessage};

use super::{App, UiRequest};
use crate::panel::side::files::FilesView;
use crate::theme::{Theme, Token};

/// Draws the app at 200 by 40 and returns the frame's buffer.
fn draw(app: &mut App) -> Buffer {
    let mut term = Terminal::new(TestBackend::new(200, 40)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    term.backend().buffer().clone()
}

/// The cell column and row of the first `+ pin` button on the buffer.
fn pin_button(buf: &Buffer) -> Option<(u16, u16)> {
    let needle: Vec<&str> = vec!["+", " ", "p", "i", "n"];
    for y in 0..buf.area.height {
        let symbols: Vec<&str> = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        if let Some(x) = symbols
            .windows(needle.len())
            .position(|window| window == needle.as_slice())
        {
            return Some((u16::try_from(x).expect("column"), y));
        }
    }
    None
}

/// Ticks and draws until the Files tab shows its `+ pin` button (its folder is read on a thread of its own), and
/// returns that button's cell and the frame.
fn settled_pin_button(app: &mut App) -> (u16, u16, Buffer) {
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        let buf = draw(app);
        if let Some((x, y)) = pin_button(&buf) {
            return (x, y, buf);
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the Files tab never drew `+ pin`:\n{}",
            screen_text(&buf)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn screen_text(buf: &Buffer) -> String {
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A left click at `(column, row)`: the side panel's body answers the release (see `App::side_body_click`).
fn click(app: &mut App, column: u16, row: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_terminal(
            Event::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            Instant::now(),
        );
    }
}

/// An app on `dir` with its conversation open and the Files tab shown, its pins `pins`.
fn files_tab(dir: &Path, pins: Vec<PathBuf>) -> App {
    let mut app = App::new(Theme::default())
        .with_session_cwd(dir.to_path_buf())
        .with_file_pins(pins);
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hello".to_owned()))),
        }]),
        Instant::now(),
    );
    draw(&mut app);
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::ALT)),
        Instant::now(),
    );
    assert_eq!(app.side.current_id(), Some("files"), "alt+3 shows the Files tab");
    app
}

fn pins_of(app: &App) -> Vec<PathBuf> {
    app.side.view::<FilesView>().expect("the Files tab").pins().to_vec()
}

#[test]
fn the_files_app_pins_the_session_folder_from_a_fresh_tab() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("notes")).expect("mkdir");
    let mut app = files_tab(dir.path(), Vec::new());
    let (x, y, buf) = settled_pin_button(&mut app);
    assert_eq!(
        buf[(x + 1, y)].fg,
        Theme::default().color(Token::Text),
        "the session folder is pinnable, so `+ pin` is normal"
    );
    click(&mut app, x, y);
    assert_eq!(
        pins_of(&app),
        [dir.path().to_path_buf()],
        "the session folder is pinned"
    );
}

#[test]
fn the_files_app_says_already_pinned_for_a_pinned_folder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = files_tab(dir.path(), vec![dir.path().to_path_buf()]);
    let (x, y, buf) = settled_pin_button(&mut app);
    assert_eq!(
        buf[(x + 1, y)].fg,
        Theme::default().color(Token::Dim),
        "the shown folder is pinned, so `+ pin` is dim"
    );
    click(&mut app, x, y);
    assert_eq!(pins_of(&app), [dir.path().to_path_buf()], "no duplicate pin");
    let shown = screen_text(&draw(&mut app));
    assert!(
        shown.contains("already pinned · x unpins"),
        "the foot says so:\n{shown}"
    );
}
