//! A paste into the panels that filter as you type (#93): it goes into the field that has the keys, on one line, and is
//! never read as keys (`j`, `k` and `y` are commands on an empty filter and on the delete question).

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand};
use spidair_tui::commands::CommandData;
use spidair_tui::overlay::Overlay;
use spidair_tui::overlay::login::LoginPanel;
use spidair_tui::overlay::model::ModelPanel;
use spidair_tui::overlay::resume::{ResumeData, ResumePanel, SessionRow};
use spidair_tui::overlay::skills::{SkillsData, SkillsPanel, Tab};

fn app_with(overlay: Overlay) -> App {
    let mut app = App::new(Theme::default());
    app.open_overlay(overlay);
    app
}

fn paste(app: &mut App, text: &str) -> Option<AppCommand> {
    app.handle_terminal(Event::Paste(text.to_owned()), Instant::now())
}

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now())
}

fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(100, 30)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    let buf = term.backend().buffer();
    (0..30)
        .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).chain(["\n"]).collect::<String>())
        .collect()
}

fn filtered_by(overlay: Overlay, text: &str) {
    let mut app = app_with(overlay);
    paste(&mut app, "jkg \r\nzzq\r");
    let shown = screen(&mut app);
    assert!(
        shown.contains("jkg  zzq"),
        "{text}: the filter holds the paste:\n{shown}"
    );
}

#[test]
fn a_paste_goes_into_the_model_filter() {
    filtered_by(Overlay::Model(ModelPanel::new(&CommandData::default(), "")), "/model");
}

#[test]
fn a_paste_goes_into_the_login_filter() {
    filtered_by(Overlay::Login(LoginPanel::new(&[], &[])), "/login");
}

#[test]
fn a_paste_goes_into_the_skills_filter() {
    let panel = SkillsPanel::with_data(SkillsData::default(), Tab::Manage);
    filtered_by(Overlay::Skills(panel), "/skills");
}

fn resume() -> Overlay {
    let data = ResumeData {
        folder: "/work".into(),
        sessions: vec![SessionRow {
            id: "01-a".into(),
            path: "/agent/sessions/w/a.jsonl".into(),
            cwd: "/work".into(),
            title: "fix the parser".into(),
            age_secs: 60,
            messages: 3,
            model: "m".into(),
            tokens: 10,
        }],
        sesync: None,
        error: None,
    };
    Overlay::Resume(ResumePanel::with_data(data, ""))
}

#[test]
fn a_paste_goes_into_the_resume_filter_and_into_the_new_name() {
    filtered_by(resume(), "/resume");

    let mut app = app_with(resume());
    press(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    paste(&mut app, " and the lexer\r");
    let shown = screen(&mut app);
    assert!(shown.contains("fix the parser and the lexer"), "{shown}");
}

#[test]
fn a_paste_does_not_answer_the_delete_question() {
    let mut app = app_with(resume());
    press(&mut app, KeyCode::Char('d'), KeyModifiers::CONTROL);
    let asked = screen(&mut app);
    assert_eq!(paste(&mut app, "y\r"), None, "nothing is deleted");
    let shown = screen(&mut app);
    assert!(
        shown.contains("Not pasted"),
        "it is said that the paste went nowhere:\n{shown}"
    );
    let question = |screen: &str| screen.lines().find(|line| line.contains("y/N")).map(str::to_owned);
    assert!(question(&asked).is_some(), "{asked}");
    assert_eq!(question(&shown), question(&asked), "the question stays as it is");
}
