//! The reminders as the operator meets them: the whole app, its keys and its pointer, against a real file.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_session::{InboxItem, Question};
use spidair_todo::{Change, RemindersFile};

use crate::Theme;
use crate::app::{App, AppCommand};
use crate::panel::settings::PanelSettings;

const WIDTH: u16 = 160;
const HEIGHT: u16 = 36;

/// The app with its motion off (a tab switch does not slide), on the reminders file `file`.
fn app_on(file: &RemindersFile) -> App {
    App::new(Theme::default())
        .with_panel_settings(PanelSettings::default().with_low_motion(true))
        .with_reminders(file.clone())
}

fn screen_at(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn screen(app: &mut App) -> String {
    screen_at(app, WIDTH, HEIGHT)
}

/// Where `needle` starts on screen (column, row).
fn at(app: &mut App, needle: &str) -> (u16, u16) {
    let drawn = screen(app);
    drawn
        .lines()
        .enumerate()
        .find_map(|(y, line)| {
            let (before, _) = line.split_once(needle)?;
            let x = before.chars().count();
            Some((u16::try_from(x).ok()?, u16::try_from(y).ok()?))
        })
        .unwrap_or_else(|| panic!("{needle:?} is on screen:\n{drawn}"))
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now());
    screen(app);
}

fn key(app: &mut App, code: KeyCode) {
    press(app, code, KeyModifiers::NONE);
}

fn letter(app: &mut App, c: char) {
    key(app, KeyCode::Char(c));
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        letter(app, c);
    }
}

fn click(app: &mut App, (column, row): (u16, u16)) {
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
        screen(app);
    }
}

/// An app on a reminders file holding `texts`, drawn once.
fn app_with(texts: &[&str]) -> (App, RemindersFile, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = RemindersFile::in_dir(dir.path());
    for text in texts {
        file.change(&Change::Add((*text).to_owned())).expect("added");
    }
    let mut app = app_on(&file);
    screen(&mut app);
    (app, file, dir)
}

/// [`app_with`], the Todo tab current with the keys.
fn on_todo(texts: &[&str]) -> (App, RemindersFile, tempfile::TempDir) {
    let (mut app, file, dir) = app_with(texts);
    app.select_view("todo");
    app.side.set_collapsed(false);
    app.side.set_focused(true);
    screen(&mut app);
    (app, file, dir)
}

/// The file's reminders: text and done.
fn saved(file: &RemindersFile) -> Vec<(String, bool)> {
    file.load()
        .expect("the file reads")
        .ordered()
        .into_iter()
        .map(|r| (r.text.clone(), r.done))
        .collect()
}

fn open(text: &str) -> (String, bool) {
    (text.to_owned(), false)
}

fn done(text: &str) -> (String, bool) {
    (text.to_owned(), true)
}

fn question() -> InboxItem {
    InboxItem::Question(Question {
        id: "q1".into(),
        text: "Which plug?".into(),
        run: None,
        options: vec!["yes".into(), "skip".into()],
        default: Some("skip".into()),
        recommended: None,
        answer: None,
        by_default: false,
        asked_at: 1,
        answered_at: None,
        done: false,
        also_asked: false,
        handle: None,
        notice: false,
        closed: None,
    })
}

#[test]
fn ctrl_n_adds_one_reminder_after_another_and_the_prompt_gets_nothing() {
    let (mut app, file, _dir) = app_with(&[]);
    press(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    typed(&mut app, "buy milk");
    key(&mut app, KeyCode::Enter);
    typed(&mut app, "call the bank");
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&file), [open("buy milk"), open("call the bank")]);
    let drawn = screen(&mut app);
    assert!(drawn.contains("o buy milk"), "{drawn}");
    assert!(drawn.contains("2 open"), "{drawn}");
    assert!(
        drawn.contains("+ add a reminder"),
        "enter on an empty row closed it:\n{drawn}"
    );
    assert_eq!(app.editor_mut().text(), "", "nothing was typed into the prompt");
}

#[test]
fn a_paste_goes_into_the_reminder_being_typed() {
    let (mut app, file, _dir) = app_with(&[]);
    press(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    // A clipboard from Windows: its line end is one space, not one per control character.
    app.handle_terminal(Event::Paste("buy\r\nmilk".to_owned()), Instant::now());
    let drawn = screen(&mut app);
    assert!(drawn.contains("buy milk"), "on one line, in the row:\n{drawn}");
    assert!(!drawn.contains("Not pasted"), "{drawn}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&file), [open("buy milk")]);
}

#[test]
fn space_checks_off_and_the_next_one_is_selected() {
    let (mut app, file, _dir) = on_todo(&["one", "two", "three"]);
    letter(&mut app, ' ');
    assert_eq!(saved(&file), [open("two"), open("three"), done("one")]);
    letter(&mut app, ' ');
    assert_eq!(
        saved(&file),
        [open("three"), done("two"), done("one")],
        "ticked in turn"
    );
    // Down to a done one: space opens it again.
    letter(&mut app, 'j');
    letter(&mut app, ' ');
    assert_eq!(file.load().expect("reads").open(), 2);
}

#[test]
fn enter_edits_in_place_and_esc_leaves_the_text_as_it_was() {
    let (mut app, file, _dir) = on_todo(&["buy milk", "other"]);
    key(&mut app, KeyCode::Enter);
    typed(&mut app, " and bread");
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&file), [open("buy milk and bread"), open("other")]);
    letter(&mut app, 'e');
    typed(&mut app, "xxx");
    key(&mut app, KeyCode::Esc);
    assert_eq!(saved(&file)[0], open("buy milk and bread"));
    assert!(!screen(&mut app).contains("xxx"));
}

#[test]
fn delete_takes_two_presses_and_any_other_key_keeps_the_reminder() {
    let (mut app, file, _dir) = on_todo(&["one", "two"]);
    letter(&mut app, 'd');
    assert!(screen(&mut app).contains("d delete · esc keep"));
    letter(&mut app, 'j');
    letter(&mut app, 'd');
    assert_eq!(saved(&file).len(), 2, "the arm was dropped by the move");
    letter(&mut app, 'd');
    assert_eq!(saved(&file), [open("one")]);
}

#[test]
fn a_click_on_the_box_checks_off_and_a_second_click_on_the_text_edits() {
    let (mut app, file, _dir) = app_with(&["buy milk", "call the bank"]);
    app.select_view("todo");
    app.side.set_collapsed(false);
    let (x, y) = at(&mut app, "o call the bank");
    click(&mut app, (x, y));
    assert_eq!(saved(&file), [open("buy milk"), done("call the bank")]);
    let text = at(&mut app, "buy milk");
    click(&mut app, text);
    click(&mut app, text);
    typed(&mut app, "!");
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&file)[0], open("buy milk!"), "the column had taken the keys");
    let add = at(&mut app, "+ add a reminder");
    click(&mut app, add);
    typed(&mut app, "water plants");
    // A click elsewhere in the pane saves what was typed.
    let other = at(&mut app, "buy milk!");
    click(&mut app, other);
    assert_eq!(saved(&file)[1], open("water plants"));
}

#[test]
fn what_is_typed_stays_when_the_prompt_takes_the_keys_back() {
    let (mut app, file, _dir) = on_todo(&[]);
    letter(&mut app, 'a');
    typed(&mut app, "half a tho");
    app.side.set_focused(false);
    typed(&mut app, "hi");
    assert_eq!(app.editor_mut().text(), "hi");
    assert!(screen(&mut app).contains("half a tho"));
    app.side.set_focused(true);
    app.handle_terminal(Event::Paste("ught\nmore".into()), Instant::now());
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&file), [open("half a thought more")]);
}

#[test]
fn a_question_takes_the_keys_in_the_lower_pane_and_tab_reaches_the_reminders() {
    let (mut app, file, _dir) = app_with(&["one"]);
    app.set_inbox(&[question()]);
    app.select_view("todo");
    app.side.set_collapsed(false);
    app.side.set_focused(true);
    let drawn = screen(&mut app);
    assert!(drawn.contains("Which plug?") && drawn.contains("o one"), "{drawn}");
    key(&mut app, KeyCode::Enter);
    assert!(
        matches!(app.take_outbox().first(), Some(AppCommand::AnswerQuestion { answer, .. }) if answer == "skip"),
        "enter answered the question"
    );
    assert_eq!(saved(&file), [open("one")]);
    key(&mut app, KeyCode::Tab);
    letter(&mut app, ' ');
    assert_eq!(saved(&file), [done("one")]);
}

#[test]
fn a_question_that_arrives_does_not_take_the_keys_from_the_reminders_in_use() {
    let (mut app, file, _dir) = on_todo(&["one", "two"]);
    letter(&mut app, 'j');
    app.set_inbox(&[question()]);
    screen(&mut app);
    letter(&mut app, 'd');
    letter(&mut app, 'd');
    assert_eq!(saved(&file), [open("one")]);
    assert!(app.take_outbox().is_empty(), "the question was not dismissed");
}

#[test]
fn a_change_made_elsewhere_shows_and_is_not_lost() {
    let (mut app, file, _dir) = on_todo(&["mine"]);
    let now = Instant::now();
    app.tick(now);
    file.change(&Change::Add("from the model".into())).expect("added");
    // Before the screen has looked again, a change of the operator's keeps the other one.
    letter(&mut app, ' ');
    assert_eq!(saved(&file), [open("from the model"), done("mine")]);
    file.change(&Change::Add("from another session".into())).expect("added");
    app.tick(now + Duration::from_secs(5));
    let drawn = screen(&mut app);
    assert!(drawn.contains("from another session"), "{drawn}");
}

#[test]
fn a_file_that_is_not_the_list_is_said_and_left_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = RemindersFile::in_dir(dir.path());
    std::fs::write(file.path(), "- milk\n- bread\n").expect("write");
    let mut app = app_on(&file);
    press(&mut app, KeyCode::Char('n'), KeyModifiers::CONTROL);
    typed(&mut app, "eggs");
    key(&mut app, KeyCode::Enter);
    let drawn = screen(&mut app);
    // The first words: where the line wraps depends on how long the path is (Windows).
    assert!(drawn.contains("Not a reminders list"), "{drawn}");
    assert!(!drawn.contains("no reminders yet"), "not said to be empty:\n{drawn}");
    assert!(drawn.contains("eggs"), "what was typed stays:\n{drawn}");
    assert_eq!(std::fs::read_to_string(file.path()).expect("read"), "- milk\n- bread\n");
}

#[test]
fn every_size_draws_with_long_and_many_reminders() {
    let long = "a very long reminder that has to wrap over several rows of a narrow column, twice over if need be";
    let texts: Vec<String> = (0..30).map(|n| format!("{n} {long}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    let (mut app, _file, _dir) = on_todo(&texts);
    app.set_inbox(&[question()]);
    for (width, height) in [(20, 6), (40, 10), (60, 14), (80, 24), (120, 30), (200, 60)] {
        screen_at(&mut app, width, height);
        for code in [
            KeyCode::Tab,
            KeyCode::Char('G'),
            KeyCode::Char('e'),
            KeyCode::Esc,
            KeyCode::Char('g'),
        ] {
            app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
            screen_at(&mut app, width, height);
        }
        app.side.set_focused(true);
    }
}

#[test]
fn the_rule_between_the_panes_moves_by_key_and_by_drag() {
    let (mut app, _file, _dir) = on_todo(&["one"]);
    let (x, start) = at(&mut app, " Agent ");
    press(&mut app, KeyCode::Up, KeyModifiers::ALT | KeyModifiers::SHIFT);
    let (_, up) = at(&mut app, " Agent ");
    assert!(up < start, "{up} < {start}");
    for (kind, row) in [
        (MouseEventKind::Down(MouseButton::Left), up),
        (MouseEventKind::Drag(MouseButton::Left), up + 8),
        (MouseEventKind::Up(MouseButton::Left), up + 8),
    ] {
        app.handle_terminal(
            Event::Mouse(MouseEvent {
                kind,
                column: x,
                row,
                modifiers: KeyModifiers::NONE,
            }),
            Instant::now(),
        );
        screen(&mut app);
    }
    let (_, dragged) = at(&mut app, " Agent ");
    assert_eq!(dragged, up + 8);
}

#[test]
fn a_long_reminder_is_edited_with_all_of_it_on_screen() {
    let long = "Call the bank about the new card before Friday and ask about the old one";
    let (mut app, file, _dir) = on_todo(&[long]);
    letter(&mut app, 'e');
    typed(&mut app, " today, then write it down");
    let drawn = screen(&mut app);
    assert!(drawn.contains("Call the bank"), "the start stays:\n{drawn}");
    assert!(drawn.contains("write it down"), "the end is there:\n{drawn}");
    key(&mut app, KeyCode::Enter);
    assert_eq!(saved(&file), [open(&format!("{long} today, then write it down"))]);
}

#[test]
fn a_question_mark_on_the_tab_lists_its_keys() {
    let (mut app, _file, _dir) = on_todo(&["one"]);
    letter(&mut app, '?');
    let drawn = screen(&mut app);
    assert!(drawn.contains("Todo keys"), "{drawn}");
    assert!(
        drawn.contains("add a reminder") && drawn.contains("check off"),
        "{drawn}"
    );
}
