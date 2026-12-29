//! The Files tab's search field through the app's key routing: Enter opens the selected result as soon as the search
//! answers, whether it was pressed after the results were drawn or at once after the query; a key release or a repeat of
//! `Esc` (the Windows console reports both) leaves the query; `esc` in a search `ctrl+p` opened from the prompt gives the
//! keys back to the prompt, and one opened on the list gives them back to the list; an image opened from the search
//! shows in the Diagrams view; and a paste that a Windows console makes of a typed line
//! and its Enter fills the query and opens the result.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_types::{AgentEvent, Message, UserMessage};

use super::{App, UiRequest};
use crate::panel::side::diagrams::DiagramsView;
use crate::panel::side::files::{FilesView, Focus, Showing};
use crate::theme::Theme;

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect::<Vec<_>>().concat();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Draws and ticks until the screen shows `needle`: the folder read, the index and the edit pane's file read answer on
/// threads of their own.
fn screen_with(app: &mut App, needle: &str) -> String {
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        let shown = screen(app, 120, 40);
        if shown.contains(needle) {
            return shown;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the screen never showed {needle:?}:\n{shown}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A key press with no modifiers.
fn press(app: &mut App, code: KeyCode) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
}

/// A key event of `kind` with no modifiers.
fn key_of_kind(app: &mut App, code: KeyCode, kind: KeyEventKind) {
    app.handle_terminal(
        Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind)),
        Instant::now(),
    );
}

/// A conversation is open, so `alt+1`..`alt+9` are the side tabs' keys (as the operator has them).
fn leave_welcome(app: &mut App) {
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hello".to_owned()))),
        }]),
        Instant::now(),
    );
}

/// An app on `dir` with the Files tab open and its search field given the keys by `ctrl+p`; the index is not waited
/// for.
fn searching_field(dir: &Path) -> App {
    let mut app = App::new(Theme::default()).with_session_cwd(dir.to_path_buf());
    leave_welcome(&mut app);
    screen(&mut app, 120, 40);
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)),
        Instant::now(),
    );
    assert_eq!(app.side.current_id(), Some("files"), "ctrl+p shows the Files tab");
    assert!(
        app.side
            .view::<FilesView>()
            .is_some_and(|files| files.focus == Focus::Search),
        "ctrl+p gives the search field the keys"
    );
    app
}

/// An app on `dir` with the Files tab open and its search field focused on `query` typed with `/`; the index is not
/// waited for.
fn searching(dir: &Path, query: &str) -> App {
    let mut app = App::new(Theme::default()).with_session_cwd(dir.to_path_buf());
    leave_welcome(&mut app);
    screen(&mut app, 120, 40);
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::ALT)),
        Instant::now(),
    );
    assert_eq!(app.side.current_id(), Some("files"), "alt+3 shows the Files tab");
    press(&mut app, KeyCode::Char('/'));
    for c in query.chars() {
        press(&mut app, KeyCode::Char(c));
    }
    assert!(
        app.side
            .view::<FilesView>()
            .is_some_and(|files| files.focus == Focus::Search),
        "the search field has the keys after `/` and the query"
    );
    app
}

/// Draws and ticks until the search results of the query `query` are in and selected (`count` of them at least).
fn results_in(app: &mut App, query: &str, count: usize) -> String {
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        let shown = screen(app, 120, 40);
        let ready = app.side.view::<FilesView>().is_some_and(|files| {
            files.focus == Focus::Search
                && files.showing() == Showing::Names
                && files.found.len() >= count
                && files.query.text == query
        });
        if ready {
            return shown;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the search index never matched {query:?}:\n{shown}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A project with `reports/quarterly-report.txt`, `reports/notes.txt` and `drafts/quarterly-draft.txt`.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(dir.path().join("reports")).expect("mkdir");
    fs::create_dir_all(dir.path().join("drafts")).expect("mkdir");
    fs::create_dir_all(dir.path().join("archive")).expect("mkdir");
    // Enough entries that the index read is still under way when a query is typed and Enter pressed at once.
    for i in 0..200 {
        fs::write(
            dir.path().join("archive").join(format!("filler-{i:03}.txt")),
            "filler\n",
        )
        .expect("write");
    }
    fs::write(dir.path().join("reports/quarterly-report.txt"), "quarterly body line\n").expect("write");
    fs::write(dir.path().join("reports/notes.txt"), "other notes\n").expect("write");
    fs::write(dir.path().join("drafts/quarterly-draft.txt"), "draft line\n").expect("write");
    dir
}

/// Enter in the Files search field opens the selected result — the file in the main view — pressing it at once after
/// typing, before the project index has answered.
#[test]
fn enter_in_the_files_search_field_opens_the_selected_result() {
    let dir = project();
    let mut app = searching(dir.path(), "quarterly-report");
    press(&mut app, KeyCode::Enter);
    let shown = screen_with(&mut app, "quarterly body line");
    assert!(
        shown.contains("quarterly body line"),
        "the file opened in the main view:\n{shown}"
    );
    assert!(
        app.side
            .view::<FilesView>()
            .is_some_and(|files| files.focus == Focus::None),
        "the list has the keys again"
    );
}

/// Enter in the Files search field on a folder match enters that folder, as Enter on the list does, and clears the
/// query.
#[test]
fn enter_on_a_folder_match_in_the_search_field_enters_the_folder() {
    let dir = project();
    let mut app = searching(dir.path(), "drafts");
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        let entered = app
            .side
            .view::<FilesView>()
            .is_some_and(|files| files.dir() == dir.path().join("drafts") && files.query.text.is_empty());
        if entered {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the folder match was not entered:\n{}",
            screen(&mut app, 120, 40)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let shown = screen_with(&mut app, "quarterly-draft.txt");
    assert!(
        shown.contains("quarterly-draft.txt"),
        "the folder's listing shows in the tree:\n{shown}"
    );
}

/// With the results already drawn, the selected one — the second match after `Down` — is the one Enter opens.
#[test]
fn enter_opens_the_selected_result_once_the_results_are_drawn() {
    let dir = project();
    let mut app = searching(dir.path(), "quarterly-");
    let _ = results_in(&mut app, "quarterly-", 2);
    let second = app
        .side
        .view::<FilesView>()
        .and_then(|files| files.found.get(1).and_then(|found| files.index.entries.get(found.at)))
        .map(|entry| entry.rel.clone())
        .expect("a second match");
    let body = if second.ends_with("quarterly-draft.txt") {
        "draft line"
    } else {
        "quarterly body line"
    };
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let shown = screen_with(&mut app, body);
    assert!(shown.contains(body), "the second match ({second}) opened:\n{shown}");
}

/// A key release of `Esc` (the Windows console reports releases) is not a key press: the field keeps the query and the
/// keys; a repeat gives the keys back to the list and leaves the query; the Enter after them opens the result.
#[test]
fn a_key_release_and_repeat_esc_leave_the_query_and_enter_opens_the_result() {
    let dir = project();
    let mut app = searching(dir.path(), "quarterly-report");
    key_of_kind(&mut app, KeyCode::Esc, KeyEventKind::Release);
    assert!(
        app.side
            .view::<FilesView>()
            .is_some_and(|files| files.query.text == "quarterly-report" && files.focus == Focus::Search),
        "a released Esc leaves the query and the field keeps the keys"
    );
    key_of_kind(&mut app, KeyCode::Esc, KeyEventKind::Repeat);
    assert!(
        app.side
            .view::<FilesView>()
            .is_some_and(|files| files.query.text == "quarterly-report" && files.focus == Focus::None),
        "a repeated Esc gives the list the keys and leaves the query"
    );
    press(&mut app, KeyCode::Enter);
    let shown = screen_with(&mut app, "quarterly body line");
    assert!(
        shown.contains("quarterly body line"),
        "the file opened in the main view:\n{shown}"
    );
}

/// A paste into the focused search field fills the query, not the prompt; a trailing line end (a Windows console reads
/// a typed line and its Enter in one read as a paste) opens the selected result.
#[test]
fn a_paste_in_the_search_field_fills_the_query_and_its_line_end_opens_the_result() {
    let dir = project();
    let mut app = searching_field(dir.path());
    app.handle_terminal(Event::Paste("quarterly-report\n".to_owned()), Instant::now());
    let shown = screen_with(&mut app, "quarterly body line");
    assert!(
        shown.contains("quarterly body line"),
        "the file opened in the main view:\n{shown}"
    );
    assert_eq!(app.editor.text(), "", "the prompt got nothing");
}

/// A paste with no line end only fills the query: the prompt gets nothing and nothing opens.
#[test]
fn a_paste_without_a_line_end_only_fills_the_query() {
    let dir = project();
    let mut app = searching_field(dir.path());
    app.handle_terminal(Event::Paste("quarterly-report".to_owned()), Instant::now());
    let _ = results_in(&mut app, "quarterly-report", 1);
    let files = app.side.view::<FilesView>().expect("the Files tab");
    assert_eq!(files.query.text, "quarterly-report");
    assert_eq!(files.focus, Focus::Search, "the field still has the keys");
    assert_eq!(app.editor.text(), "", "the prompt got nothing");
}

/// `esc` in the search field that `ctrl+p` opened from the prompt gives the keys back to the prompt in one press: the
/// Files tab lets go of the keys and the next key is typed into the prompt.
#[test]
fn esc_from_a_search_that_ctrl_p_opened_gives_the_prompt_the_keys() {
    let dir = project();
    let mut app = searching_field(dir.path());
    press(&mut app, KeyCode::Esc);
    assert!(!app.side.focused(), "one esc takes the keys from the Files tab");
    press(&mut app, KeyCode::Char('h'));
    assert_eq!(app.editor.text(), "h", "the next key is typed into the prompt");
}

/// `esc` in a search opened on the list (`/`) gives the keys back to the list, not to the prompt.
#[test]
fn esc_from_a_search_opened_on_the_list_gives_the_list_the_keys() {
    let dir = project();
    let mut app = searching(dir.path(), "quarterly");
    press(&mut app, KeyCode::Esc);
    assert!(app.side.focused(), "the Files tab keeps the keys");
    assert!(
        app.side
            .view::<FilesView>()
            .is_some_and(|files| files.focus == Focus::None),
        "the search field gave the keys to the list"
    );
    assert_eq!(app.editor.text(), "", "the prompt got nothing");
}

/// Enter on a PNG in the Files search opens it in the Diagrams view, the image view, not in an editor tab.
#[test]
fn enter_on_a_png_in_the_files_search_opens_the_diagrams_image_view() {
    let dir = project();
    fs::write(dir.path().join("reports/known.png"), b"\x89PNG\r\n\x1a\n").expect("write");
    let mut app = searching(dir.path(), "known");
    let _ = results_in(&mut app, "known", 1);
    press(&mut app, KeyCode::Enter);
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        if app.side.current_id() == Some("diagrams") {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the image did not open in the Diagrams view:\n{}",
            screen(&mut app, 120, 40)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        app.diagrams().map(DiagramsView::count),
        Some(1),
        "the PNG is listed in the Diagrams view"
    );
    assert!(!app.edit.is_open(), "no editor tab");
    assert!(
        !screen(&mut app, 120, 40).contains("Error:"),
        "no editor tab with an error"
    );
}
