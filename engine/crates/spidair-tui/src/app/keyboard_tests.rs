//! One owner of the keyboard (issue #109, point 4): a key or a paste goes to the part that has the keys. When that part does
//! not use it, it goes nowhere: not into the prompt's draft, and not into another part.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_approve::AskRequest;
use spidair_session::{InboxItem, Question};

use super::{App, AppCommand, Reply};
use crate::commands::CommandData;
use crate::dialog::{ApprovalDialog, Dialog};
use crate::keyboard::KeyOwner;
use crate::overlay::Overlay;
use crate::overlay::model::ModelPanel;
use crate::overlay::resume::ResumePanel;
use crate::theme::Theme;

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
/// The text that waits in the prompt.
const DRAFT: &str = "my draft";

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), Instant::now())
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c), NONE);
    }
}

fn paste(app: &mut App, text: &str) {
    assert_eq!(app.handle_terminal(Event::Paste(text.to_owned()), Instant::now()), None);
}

fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(140, 40)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    let row = |y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>();
    (0..buf.area.height).map(row).collect::<Vec<_>>().join("\n")
}

/// Ticks and draws until the screen shows `needle` (files are read on threads of their own).
fn wait_for(app: &mut App, needle: &str) {
    let start = Instant::now();
    loop {
        app.tick(Instant::now());
        let shown = screen(app);
        if shown.contains(needle) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no {needle:?} in\n{shown}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An app in a folder with two files, with a draft in the prompt.
fn app_with_draft() -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("a.txt"), "alpha\nbeta\n").expect("write");
    fs::write(dir.path().join("b.txt"), "other\n").expect("write");
    let mut app = App::new(Theme::default()).with_session_cwd(dir.path().to_path_buf());
    screen(&mut app);
    typed(&mut app, DRAFT);
    (dir, app)
}

/// [`app_with_draft`] with `a.txt` open in the file pane, which has the keys.
fn app_with_file() -> (tempfile::TempDir, App) {
    let (dir, mut app) = app_with_draft();
    let file = dir.path().join("a.txt");
    app.open_edit_view(Some(file), None, Instant::now());
    wait_for(&mut app, "alpha");
    assert_eq!(app.keyboard.owner(), KeyOwner::File);
    (dir, app)
}

fn draft(app: &App) -> String {
    app.editor.text()
}

/// Whether a text field or a box of the side tab takes every key.
fn in_field(app: &App) -> bool {
    app.side.takes_text() || app.side.modal()
}

fn question() -> Dialog {
    Dialog::Approval(ApprovalDialog::new(&AskRequest {
        tool: "write".to_owned(),
        pattern: "write".to_owned(),
        summary: "write `a`".to_owned(),
        detail: "text".to_owned(),
        offers_session: true,
        deny_focused: false,
    }))
}

#[test]
fn a_key_that_a_side_tab_does_not_use_goes_nowhere() {
    for tab in [
        "agents", "diagrams", "files", "git", "notes", "todo", "board", "settings",
    ] {
        let (_dir, mut app) = app_with_draft();
        assert!(app.side.focus_view(tab), "{tab}");
        screen(&mut app);
        let keys = [
            KeyCode::Char('k'),
            KeyCode::Char('z'),
            KeyCode::Up,
            KeyCode::Backspace,
            KeyCode::Delete,
        ];
        for code in keys {
            assert_eq!(press(&mut app, code, NONE), None, "{tab}: {code:?}");
            assert_eq!(draft(&app), DRAFT, "{tab}: {code:?}");
        }
    }
}

#[test]
fn enter_and_space_in_an_empty_agents_tab_send_and_type_nothing() {
    let (_dir, mut app) = app_with_draft();
    app.side.focus_view("agents");
    screen(&mut app);
    for code in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Char('j')] {
        assert_eq!(press(&mut app, code, NONE), None, "{code:?}");
        assert_eq!(draft(&app), DRAFT, "{code:?}");
    }
}

#[test]
fn a_key_that_the_file_pane_does_not_use_goes_nowhere() {
    let (_dir, mut app) = app_with_file();
    // The Files tab beside it was the one to get them before.
    app.side.select("files");
    for code in [
        KeyCode::Char('z'),
        KeyCode::Char('9'),
        KeyCode::Backspace,
        KeyCode::Enter,
    ] {
        assert_eq!(press(&mut app, code, NONE), None, "{code:?}");
        assert_eq!(draft(&app), DRAFT, "{code:?}");
    }
}

#[test]
fn whoever_takes_the_keys_takes_them_from_the_one_before() {
    let (dir, mut app) = app_with_file();
    let owner = |app: &App| (app.edit.is_focused(), app.side.focused(), app.key_owner());
    assert_eq!(owner(&app), (true, false, Some("editor".to_owned())));
    press(&mut app, KeyCode::Char('4'), ALT);
    let side = "side panel · Git · changes".to_owned();
    assert_eq!(
        owner(&app),
        (false, true, Some(side)),
        "alt+4 took the keys from the file"
    );
    app.open_edit_view(Some(dir.path().join("b.txt")), None, Instant::now());
    assert_eq!(
        owner(&app),
        (true, false, Some("editor".to_owned())),
        "the opened file took them back"
    );
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(
        owner(&app),
        (false, false, None),
        "one esc is the way back to the prompt"
    );
    typed(&mut app, "!");
    assert_eq!(draft(&app), format!("{DRAFT}!"));
}

#[test]
fn a_file_that_closes_gives_the_keys_back_and_the_column_keeps_its_own() {
    let (dir, mut app) = app_with_file();
    let file = app.edit.path().map(PathBuf::from).expect("the open file");
    app.show_main(crate::panel::tabs::Current::Agent);
    assert_eq!(app.keyboard.owner(), KeyOwner::Prompt);
    app.open_edit_view(Some(dir.path().join("b.txt")), None, Instant::now());
    app.side.focus_view("files");
    app.edit.close_tab(&file);
    assert_eq!(
        app.keyboard.owner(),
        KeyOwner::Side,
        "a hidden file has no keys to give back"
    );
}

#[test]
fn a_paste_goes_into_the_field_that_has_the_keys() {
    for tab in ["jobs", "files", "git"] {
        let (_dir, mut app) = app_with_draft();
        app.side.focus_view(tab);
        screen(&mut app);
        press(&mut app, KeyCode::Char('/'), NONE);
        assert!(in_field(&app), "{tab}: the field is open");
        paste(&mut app, "needle");
        assert_eq!(draft(&app), DRAFT, "{tab}");
        let shown = screen(&mut app);
        assert!(shown.contains("needle"), "{tab}:\n{shown}");
    }
}

#[test]
fn a_paste_into_a_typed_answer_is_the_answer() {
    let (_dir, mut app) = app_with_draft();
    app.set_inbox(&[InboxItem::Question(Question {
        id: "q".into(),
        text: "Which one?".into(),
        run: None,
        options: vec!["one".into()],
        default: None,
        recommended: None,
        answer: None,
        by_default: false,
        asked_at: 1,
        answered_at: None,
        done: false,
        also_asked: false,
    })]);
    app.side.focus_view("todo");
    screen(&mut app);
    press(&mut app, KeyCode::Char('e'), NONE);
    paste(&mut app, "the second\none");
    press(&mut app, KeyCode::Enter, NONE);
    let answer = AppCommand::AnswerQuestion {
        id: "q".into(),
        answer: "the second one".into(),
    };
    assert_eq!(app.take_outbox(), [answer]);
    assert_eq!(draft(&app), DRAFT);
}

#[test]
fn a_paste_that_nobody_takes_is_said_and_lands_nowhere() {
    let said = "Not pasted: ";
    let (_dir, mut app) = app_with_draft();
    app.side.focus_view("files");
    paste(&mut app, "lost?");
    assert_eq!(draft(&app), DRAFT);
    let shown = screen(&mut app);
    assert!(shown.contains(said) && shown.contains("side panel · Files"), "{shown}");

    // The file is not being edited; then it is, but the column has the keys.
    let (dir, mut app) = app_with_file();
    paste(&mut app, "lost?");
    assert!(screen(&mut app).contains(said));
    press(&mut app, KeyCode::Char('i'), NONE);
    paste(&mut app, "kept ");
    assert!(app.edit.dirty(), "the file that is edited takes a paste");
    press(&mut app, KeyCode::Char('4'), ALT);
    paste(&mut app, "elsewhere");
    assert_eq!(draft(&app), DRAFT);
    press(&mut app, KeyCode::Tab, NONE);
    press(&mut app, KeyCode::Char('s'), CTRL);
    let file = dir.path().join("a.txt");
    let start = Instant::now();
    while !fs::read_to_string(&file).expect("read").contains("kept") {
        app.tick(Instant::now());
        assert!(start.elapsed() < Duration::from_secs(10), "never saved");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fs::read_to_string(&file).expect("read"), "kept alpha\nbeta\n");
}

#[test]
fn a_paste_with_a_question_in_front_is_said_or_goes_on_with_the_typing() {
    let (_dir, mut app) = app_with_draft();
    app.last_typed = None;
    app.dialogs.push_back((question(), Reply::Report));
    paste(&mut app, "lost?");
    assert_eq!(draft(&app), DRAFT);
    assert!(screen(&mut app).contains("Not pasted: the question in front"));
    // The question came while he was typing: the keys are still the prompt's, and so is the paste.
    app.last_typed = Some(Instant::now());
    paste(&mut app, " and more");
    assert_eq!(draft(&app), format!("{DRAFT} and more"));
    assert_eq!(app.dialogs.len(), 1);
}

#[test]
fn a_paste_into_the_find_bar_is_the_query() {
    let (_dir, mut app) = app_with_draft();
    app.open_find();
    paste(&mut app, "needle\nsecond line");
    assert_eq!(draft(&app), DRAFT);
    let shown = screen(&mut app);
    assert!(shown.contains("needle") && !shown.contains("second line"), "{shown}");
}

#[test]
fn a_paste_into_a_panel_in_front_filters_it() {
    let (_dir, mut app) = app_with_draft();
    app.open_overlay(Overlay::Model(ModelPanel::new(&CommandData::default(), "")));
    paste(&mut app, "sonnet\n");
    assert!(screen(&mut app).contains("sonnet"));
    press(&mut app, KeyCode::Esc, NONE);
    press(&mut app, KeyCode::Esc, NONE);
    assert!(app.overlay.is_none());
    app.open_overlay(Overlay::Resume(ResumePanel::new("")));
    // `k` typed on an empty filter is a move.
    app.handle_terminal(Event::Paste("kernel".to_owned()), Instant::now());
    assert!(screen(&mut app).contains("kernel"));
    assert_eq!(draft(&app), DRAFT);
}

#[test]
fn tab_is_the_command_lists_and_a_fields_before_it_moves_the_keys() {
    let (_dir, mut app) = app_with_file();
    press(&mut app, KeyCode::Esc, NONE);
    app.editor.set_text("");
    typed(&mut app, "/mod");
    assert!(app.completion.is_open(), "the command list is open");
    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(draft(&app).trim_end(), "/model", "tab completes the command");
    assert_eq!(app.keyboard.owner(), KeyOwner::Prompt);
    app.editor.set_text("");
    // The path field of the Files tab.
    app.side.focus_view("files");
    press(&mut app, KeyCode::Char('l'), CTRL);
    assert!(in_field(&app), "the path field is open");
    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(app.keyboard.owner(), KeyOwner::Side, "tab is the field's");
    press(&mut app, KeyCode::Esc, NONE);
    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(app.keyboard.owner(), KeyOwner::File, "from the list it moves the keys");
    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(app.keyboard.owner(), KeyOwner::Side);
}

#[test]
fn a_command_typed_in_a_list_leaves_a_draft_alone() {
    let (_dir, mut app) = app_with_draft();
    app.side.focus_view("files");
    screen(&mut app);
    typed(&mut app, "/model");
    assert_eq!(draft(&app), DRAFT);
    assert_eq!(app.keyboard.owner(), KeyOwner::Side, "the `/` opened the list's filter");
    // With an empty prompt it is the command, as before.
    let (_dir, mut app) = app_with_draft();
    app.editor.set_text("");
    app.side.focus_view("files");
    screen(&mut app);
    typed(&mut app, "/model");
    assert_eq!(draft(&app), "/model");
    assert_eq!(app.keyboard.owner(), KeyOwner::Prompt);
}
