//! `/rewind` through the app's table: the typed line sends the host its command (the host lists the turns and runs the
//! dialogs), the row is in the table with its description, and the completion list offers it.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::TABLE;

const NONE: KeyModifiers = KeyModifiers::NONE;

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, NONE)), Instant::now())
}

/// Types `line` and presses Enter; the sent command, if any, is returned.
fn run_line(app: &mut App, line: &str) -> Option<AppCommand> {
    for c in line.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None, "typing {c}");
    }
    press(app, KeyCode::Enter)
}

/// The text of the screen (80 x 12), rows joined.
fn screen_text(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(80, 12)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..12)
        .flat_map(|y| (0..80).map(move |x| (x, y)))
        .map(|(x, y)| buf[(x, y)].symbol().to_owned())
        .collect()
}

#[test]
fn rewind_asks_the_host_for_the_rewind_dialogs() {
    let mut app = App::new(Theme::default());
    assert_eq!(run_line(&mut app, "/rewind"), Some(AppCommand::Rewind));
    assert!(!app.should_quit());
    assert_eq!(app.dialogs(), 0, "the app opens no dialog of its own: the host does");
}

#[test]
fn rewind_is_a_table_row_with_its_description() {
    let row = TABLE.iter().find(|c| c.name == "rewind").expect("in TABLE");
    assert_eq!(
        row.description,
        "Put the files back as they were before an earlier turn"
    );
    assert_eq!(row.argument_hint, None);
    assert_eq!(row.summary(), row.description);
}

#[test]
fn rewind_is_offered_in_the_completion_list() {
    let mut app = App::new(Theme::default());
    app.handle_ui(UiRequest::SetCommandData(Box::default()), Instant::now());
    for c in "/rew".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let screen = screen_text(&mut app);
    assert!(screen.contains("rewind  Put the files back"), "{screen}");
}

#[test]
fn a_bare_rewind_is_the_only_form() {
    // Like the line mode, `/rewind` takes no argument: the arguments are not a turn number (the dialog asks).
    let mut app = App::new(Theme::default());
    assert_eq!(run_line(&mut app, "/rewind 2"), Some(AppCommand::Rewind));
}

#[test]
fn the_overwrite_prompt_defaults_to_no() {
    // Enter answers no; `y` answers yes (the same dialog as `Confirm`, started on No).
    let mut app = App::new(Theme::default());
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.handle_ui(
        UiRequest::ConfirmDefaultNo {
            title: "Overwrite 1 files changed outside the agent?".into(),
            message: "a.txt".into(),
            reply: tx,
        },
        Instant::now(),
    );
    assert_eq!(app.dialogs(), 1);
    assert_eq!(press(&mut app, KeyCode::Enter), None);
    assert_eq!(rx.try_recv(), Ok(false));
    assert_eq!(app.dialogs(), 0);

    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.handle_ui(
        UiRequest::ConfirmDefaultNo {
            title: "Overwrite?".into(),
            message: String::new(),
            reply: tx,
        },
        Instant::now(),
    );
    press(&mut app, KeyCode::Char('y'));
    assert_eq!(rx.try_recv(), Ok(true));
}

#[test]
fn esc_at_the_overwrite_prompt_is_no() {
    let mut app = App::new(Theme::default());
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    app.handle_ui(
        UiRequest::ConfirmDefaultNo {
            title: "Overwrite?".into(),
            message: String::new(),
            reply: tx,
        },
        Instant::now(),
    );
    press(&mut app, KeyCode::Esc);
    assert_eq!(rx.try_recv(), Ok(false));
}
