#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a failed unwrap is the failure"
)]
//! The `ask_user_question` dialog driven through [`App`]: keys and mouse events in, the screen out (a `TestBackend`),
//! and the answers on the request's reply channel.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::{Backend, TestBackend};
use serde_json::{Value, json};
use spidair_ask::{AnswerKind, Answers, AskRequest, Questionnaire};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use tokio::sync::oneshot;

/// The screen as text, one line per row, trailing blanks trimmed.
fn screen(app: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect()
}

/// The screen row that contains `needle`.
fn row_of(lines: &[String], needle: &str) -> u16 {
    let y = lines.iter().position(|l| l.contains(needle));
    u16::try_from(y.unwrap_or_else(|| panic!("no row with {needle:?} in {lines:#?}"))).unwrap()
}

/// Opens a questionnaire of `questions` (the tool's JSON arguments); returns the app and the reply channel.
fn open(questions: &Value) -> (App, oneshot::Receiver<Option<Answers>>) {
    let questionnaire = Questionnaire::from_args(json!({ "questions": questions })).unwrap();
    let (reply, answers) = oneshot::channel();
    let mut app = App::new(Theme::default());
    app.handle_ui(UiRequest::Ask(AskRequest { questionnaire, reply }), Instant::now());
    assert_eq!(app.dialogs(), 1, "the questionnaire is shown as a dialog");
    (app, answers)
}

fn send(app: &mut App, ev: Event) -> Option<AppCommand> {
    app.handle_terminal(ev, Instant::now())
}

fn key(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    send(app, Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

fn keys(app: &mut App, codes: &[KeyCode]) {
    for code in codes {
        key(app, *code);
    }
}

fn text(app: &mut App, s: &str) {
    for c in s.chars() {
        key(app, KeyCode::Char(c));
    }
}

fn click(app: &mut App, column: u16, row: u16) {
    send(
        app,
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
    );
}

fn library() -> Value {
    json!([{
        "question": "Which library should we use?",
        "header": "Library",
        "options": [
            {"label": "serde", "description": "The standard choice", "preview": "let x: u8 = 1;\nlet y = x + 1;"},
            {"label": "nanoserde", "description": "Smaller and simpler"},
        ],
    }])
}

fn reply(rx: &mut oneshot::Receiver<Option<Answers>>) -> Option<Answers> {
    rx.try_recv().expect("the reply was sent")
}

#[test]
fn single_select_enter_sends_the_chosen_label() {
    let (mut app, mut rx) = open(&library());
    keys(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(app.dialogs(), 0, "the dialog is gone once answered");
    let answers = reply(&mut rx).unwrap();
    assert_eq!(answers.len(), 1);
    assert_eq!(answers[0].kind, AnswerKind::Option);
    assert_eq!(answers[0].answer.as_deref(), Some("nanoserde"));
    assert_eq!(answers[0].question, "Which library should we use?");
}

#[test]
fn esc_abandons_and_the_reply_is_none() {
    let (mut app, mut rx) = open(&library());
    key(&mut app, KeyCode::Esc);
    assert_eq!(app.dialogs(), 0);
    assert_eq!(reply(&mut rx), None);
}

#[test]
fn number_key_answers_and_the_typed_row_takes_text() {
    let (mut app, mut rx) = open(&library());
    key(&mut app, KeyCode::Char('3'));
    text(&mut app, "tiny-json");
    let lines = screen(&mut app, 100, 30);
    assert!(
        lines.iter().any(|l| l.contains("tiny-json")),
        "the typed text shows on its row: {lines:#?}"
    );
    key(&mut app, KeyCode::Enter);
    let answers = reply(&mut rx).unwrap();
    assert_eq!(answers[0].kind, AnswerKind::Custom);
    assert_eq!(answers[0].answer.as_deref(), Some("tiny-json"));
}

#[test]
fn multi_select_toggles_and_next_commits_both() {
    let (mut app, mut rx) = open(&json!([{
        "question": "Which features?",
        "header": "Features",
        "multiSelect": true,
        "options": [
            {"label": "auth", "description": "log in"},
            {"label": "audit", "description": "log everything"},
            {"label": "export", "description": "download"},
        ],
    }]));
    keys(
        &mut app,
        &[
            KeyCode::Char(' '),
            KeyCode::Down,
            KeyCode::Enter,
            KeyCode::Down,
            KeyCode::Down,
        ],
    );
    let lines = screen(&mut app, 100, 30);
    assert!(
        lines.iter().any(|l| l.contains("2. [✔] audit")),
        "Enter toggles on a multi-select row: {lines:#?}"
    );
    assert!(lines.iter().any(|l| l.contains("1. [✔] auth")), "{lines:#?}");
    keys(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    let answers = reply(&mut rx).unwrap();
    assert_eq!(answers[0].kind, AnswerKind::Multi);
    assert_eq!(answers[0].selected, ["auth", "audit"]);
}

#[test]
fn preview_of_the_focused_option_is_shown_beside_the_list() {
    let (mut app, _rx) = open(&library());
    let lines = screen(&mut app, 120, 30);
    assert!(
        lines.iter().any(|l| l.contains("┌") && l.contains("┐")),
        "a preview box: {lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("let x: u8 = 1;")),
        "the preview text: {lines:#?}"
    );
    let first = &lines[usize::from(row_of(&lines, "1. serde"))];
    assert!(
        first.contains('┌'),
        "the box starts beside the first option: {lines:#?}"
    );
    keys(&mut app, &[KeyCode::Down]);
    let lines = screen(&mut app, 120, 30);
    assert!(
        lines.iter().any(|l| l.contains("No preview available")),
        "no preview on this option: {lines:#?}"
    );
}

#[test]
fn narrow_screens_stack_the_preview_below_the_list() {
    let (mut app, _rx) = open(&library());
    let lines = screen(&mut app, 80, 40);
    let option = row_of(&lines, "2. nanoserde");
    let preview = row_of(&lines, "let x: u8 = 1;");
    assert!(preview > option + 1, "the preview comes after the options when stacked");
}

#[test]
fn multi_question_flow_gives_every_answer_through_submit() {
    let (mut app, mut rx) = open(&json!([
        {"question": "Auth method?", "header": "Auth", "options": [
            {"label": "token", "description": "a bearer token"},
            {"label": "cookie", "description": "a session cookie"}]},
        {"question": "Storage?", "header": "Storage", "multiSelect": true, "options": [
            {"label": "disk", "description": "files"},
            {"label": "memory", "description": "ram"}]},
    ]));
    key(&mut app, KeyCode::Char('2'));
    let lines = screen(&mut app, 100, 30);
    assert!(
        lines.iter().any(|l| l.contains("Storage?")),
        "the second question is in front: {lines:#?}"
    );
    keys(
        &mut app,
        &[
            KeyCode::Char(' '),
            KeyCode::Down,
            KeyCode::Down,
            KeyCode::Down,
            KeyCode::Enter,
        ],
    );
    let lines = screen(&mut app, 100, 30);
    assert!(lines.iter().any(|l| l.contains("Review your answers")), "{lines:#?}");
    assert!(
        lines.iter().any(|l| l.contains("Ready to submit your answers?")),
        "{lines:#?}"
    );
    key(&mut app, KeyCode::Enter);
    assert_eq!(app.dialogs(), 0);
    let answers = reply(&mut rx).unwrap();
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0].answer.as_deref(), Some("cookie"));
    assert_eq!(answers[1].selected, ["disk"]);
}

#[test]
fn submit_tab_warns_about_unanswered_questions_and_cancel_abandons() {
    let (mut app, mut rx) = open(&json!([
        {"question": "Auth method?", "header": "Auth", "options": [
            {"label": "token", "description": "a bearer token"},
            {"label": "cookie", "description": "a session cookie"}]},
        {"question": "Storage?", "header": "Storage", "options": [
            {"label": "disk", "description": "files"},
            {"label": "memory", "description": "ram"}]},
    ]));
    key(&mut app, KeyCode::Char('1'));
    keys(&mut app, &[KeyCode::Tab]);
    let lines = screen(&mut app, 100, 30);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Answer remaining questions before submitting: Storage")),
        "{lines:#?}"
    );
    keys(&mut app, &[KeyCode::Down, KeyCode::Enter]);
    assert_eq!(app.dialogs(), 0);
    assert_eq!(reply(&mut rx), None, "Cancel on the Submit tab abandons");
}

#[test]
fn clicking_an_option_row_selects_it_and_a_second_click_confirms() {
    let (mut app, mut rx) = open(&library());
    let lines = screen(&mut app, 100, 30);
    let y = row_of(&lines, "2. nanoserde");
    click(&mut app, 5, y);
    assert_eq!(app.dialogs(), 1, "the first click only focuses the row");
    click(&mut app, 5, y);
    assert_eq!(app.dialogs(), 0, "a click on the focused row confirms it");
    assert_eq!(reply(&mut rx).unwrap()[0].answer.as_deref(), Some("nanoserde"));
}

#[test]
fn a_click_outside_the_dialog_does_nothing_and_the_wheel_moves_the_focus() {
    let (mut app, mut rx) = open(&library());
    let lines = screen(&mut app, 100, 30);
    let y = row_of(&lines, "1. serde");
    click(&mut app, 5, 0);
    assert_eq!(app.dialogs(), 1, "above the dialog: nothing");
    send(
        &mut app,
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 5,
            row: y,
            modifiers: KeyModifiers::NONE,
        }),
    );
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        reply(&mut rx).unwrap()[0].answer.as_deref(),
        Some("nanoserde"),
        "the wheel focused the next row"
    );
}

#[test]
fn the_typed_row_takes_pasted_text_and_the_cursor_shows_on_it() {
    let (mut app, mut rx) = open(&library());
    key(&mut app, KeyCode::Char('3'));
    send(&mut app, Event::Paste("two words".into()));
    let lines = screen(&mut app, 100, 30);
    assert!(lines.iter().any(|l| l.contains("two words")), "{lines:#?}");
    let row = row_of(&lines, "two words");
    let before = lines[usize::from(row)].split("two words").next().unwrap();
    let end = u16::try_from(before.chars().count() + "two words".len()).unwrap();
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let cursor = term.backend_mut().get_cursor_position().unwrap();
    assert_eq!((cursor.x, cursor.y), (end, row), "the cursor is after the pasted text");
    key(&mut app, KeyCode::Enter);
    assert_eq!(reply(&mut rx).unwrap()[0].answer.as_deref(), Some("two words"));
}

#[test]
fn the_questionnaire_queues_behind_another_dialog_like_any_other() {
    let (mut app, mut rx) = open(&library());
    let (reply_tx, _reply_rx) = oneshot::channel();
    app.handle_ui(
        UiRequest::Input {
            title: "Name".into(),
            placeholder: None,
            masked: false,
            reply: reply_tx,
        },
        Instant::now(),
    );
    assert_eq!(app.dialogs(), 2);
    key(&mut app, KeyCode::Esc);
    assert_eq!(reply(&mut rx), None, "Esc answers the questionnaire in front");
    assert_eq!(app.dialogs(), 1, "the input dialog is next");
}
