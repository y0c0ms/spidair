//! A screen under eighty columns: the side column takes the whole body, so a file opened from it must take the body back. It had
//! the keys behind the column: `x` and `y` there discarded a change that was never on the screen.

use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use super::App;
use super::git_tab_tests::{clean_repo, leave_welcome, screen};
use crate::theme::Theme;

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
}

/// Ticks on real time until `text` is on the screen.
fn wait_for(app: &mut App, width: u16, text: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.tick(Instant::now());
        let shown = screen(app, width, 30);
        if shown.contains(text) {
            return shown;
        }
        assert!(Instant::now() < deadline, "{text:?} is not on the screen:\n{shown}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The Git tab of a repository with one changed file, and that file opened from it with `enter`.
fn open_the_change(dir: &Path, width: u16) -> App {
    clean_repo(dir);
    std::fs::write(dir.join("a.txt"), "changed\n").expect("write");
    let mut app = App::new(Theme::default()).with_session_cwd(dir.to_path_buf());
    leave_welcome(&mut app);
    screen(&mut app, width, 30);
    press(&mut app, KeyCode::Char('4'), KeyModifiers::ALT);
    wait_for(&mut app, width, "M a.txt");
    for _ in 0..2 {
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    app
}

#[test]
fn a_file_opened_from_a_column_over_the_whole_screen_is_seen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = open_the_change(dir.path(), 70);
    let shown = wait_for(&mut app, 70, "~ changed");
    assert!(shown.contains("MARKED a.txt") && !shown.contains("STAGED"), "{shown}");
    assert!(app.side.shows_rail() && !app.side.focused());
    press(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    let asked = screen(&mut app, 70, 30);
    assert!(asked.contains("discard change 1/1?"), "{asked}");
    // The tab key brings the column back over the file.
    press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    press(&mut app, KeyCode::Char('4'), KeyModifiers::ALT);
    assert!(app.side.takes_over());
}

#[test]
fn a_file_opened_from_a_column_beside_the_chat_leaves_the_column() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut app = open_the_change(dir.path(), 120);
    let shown = wait_for(&mut app, 120, "MARKED a.txt");
    assert!(shown.contains("STAGED") && !app.side.shows_rail(), "{shown}");
}
