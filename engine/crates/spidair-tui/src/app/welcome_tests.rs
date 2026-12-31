//! The welcome screen's keys: `alt+1` to `alt+3` resume the three newest sessions it lists, when that row exists. A
//! missing row falls through to the side panel's tab key, and once a conversation is open (or the side column has the
//! keys) they are the side panel's tab keys again. A plain digit always types into the prompt.
//!
//! Everything goes through [`App::handle_terminal`], on a `TestBackend` screen drawn as the operator sees it, so the
//! assertions are about what the key does on screen and what the host is asked to do.

use std::time::Instant;

use crate::boot::welcome_data::{Recent, WelcomeSession, WelcomeUsage};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::{App, AppCommand};
use crate::app::UiRequest;
use crate::theme::Theme;
use spidair_types::{AgentEvent, Message, UserMessage};

const ALT: KeyModifiers = KeyModifiers::ALT;

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), Instant::now())
}

/// Draws the screen once, so the side column lays out as it does on screen.
fn draw(app: &mut App) {
    let mut term = Terminal::new(TestBackend::new(100, 30)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
}

/// The welcome's background read has arrived with `ids` as the earlier sessions, newest first.
fn with_sessions(app: &mut App, ids: &[&str]) {
    let sessions = ids
        .iter()
        .enumerate()
        .map(|(i, id)| WelcomeSession {
            id: (*id).to_owned(),
            title: format!("question {i}"),
            named: false,
            model: None,
            mtime_ms: 1_000 - i as u64,
        })
        .collect();
    app.handle_ui(
        UiRequest::SetRecent(Box::new(Recent {
            sessions,
            activity: None,
            extensions: 0,
            context_files: 0,
            usage: WelcomeUsage::empty(),
        })),
        Instant::now(),
    );
}

#[test]
fn alt_one_to_three_resume_the_three_newest_sessions() {
    let mut app = App::new(Theme::default());
    with_sessions(&mut app, &["s-new", "s-mid", "s-old", "s-oldest"]);
    assert_eq!(
        press(&mut app, KeyCode::Char('1'), ALT),
        Some(AppCommand::Resume("s-new".into()))
    );
    assert_eq!(
        press(&mut app, KeyCode::Char('2'), ALT),
        Some(AppCommand::Resume("s-mid".into()))
    );
    assert_eq!(
        press(&mut app, KeyCode::Char('3'), ALT),
        Some(AppCommand::Resume("s-old".into()))
    );
}

#[test]
fn a_plain_digit_types_into_the_prompt_and_does_not_resume() {
    let mut app = App::new(Theme::default());
    with_sessions(&mut app, &["s-new", "s-mid", "s-old"]);
    draw(&mut app);
    assert_eq!(press(&mut app, KeyCode::Char('1'), KeyModifiers::NONE), None);
    assert_eq!(app.editor.text(), "1", "the digit is typed into the prompt");
    assert!(app.welcome_shows(), "typing does not leave the welcome screen");
}

#[test]
fn alt_four_and_up_still_switch_the_side_tab_on_the_welcome_screen() {
    let mut app = App::new(Theme::default());
    with_sessions(&mut app, &["s-new", "s-mid", "s-old"]);
    draw(&mut app);
    let before = app.side.current_id();
    assert_eq!(press(&mut app, KeyCode::Char('4'), ALT), None);
    assert_ne!(app.side.current_id(), before, "alt+4 shows the fourth side tab");
    assert!(app.welcome_shows(), "the tab key does not open a conversation");
}

#[test]
fn after_a_conversation_opens_alt_one_switches_the_side_tab_again() {
    let mut app = App::new(Theme::default());
    with_sessions(&mut app, &["s-new"]);
    draw(&mut app);
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hello".to_owned()))),
        }]),
        Instant::now(),
    );
    assert!(!app.welcome_shows(), "a conversation leaves the welcome screen");
    press(&mut app, KeyCode::Char('2'), ALT);
    assert_eq!(app.side.current_id(), Some("diagrams"), "alt+2 is the Diagrams tab");
    assert_eq!(
        press(&mut app, KeyCode::Char('1'), ALT),
        None,
        "alt+1 does not resume here"
    );
    assert_eq!(app.side.current_id(), Some("agents"));
}

#[test]
fn alt_three_with_only_two_sessions_opens_the_third_side_tab() {
    let mut app = App::new(Theme::default());
    with_sessions(&mut app, &["s-new", "s-mid"]);
    draw(&mut app);
    assert_eq!(
        press(&mut app, KeyCode::Char('1'), ALT),
        Some(AppCommand::Resume("s-new".into()))
    );
    assert_eq!(press(&mut app, KeyCode::Char('3'), ALT), None);
    assert_eq!(
        app.side.current_id(),
        Some("files"),
        "no third row: alt+3 is the Files tab"
    );
    assert!(app.welcome_shows(), "a tab key does not open a conversation");
}

#[test]
fn alt_one_before_the_sessions_arrive_opens_the_first_side_tab() {
    let mut app = App::new(Theme::default());
    draw(&mut app);
    assert_eq!(press(&mut app, KeyCode::Char('1'), ALT), None);
    assert_eq!(
        app.side.current_id(),
        Some("agents"),
        "no row yet: alt+1 is the Agents tab"
    );
    assert!(app.welcome_shows());
}

#[test]
fn a_focused_side_column_keeps_alt_one_to_three_as_its_tab_keys() {
    let mut app = App::new(Theme::default());
    with_sessions(&mut app, &["s-new", "s-mid", "s-old"]);
    draw(&mut app);
    press(&mut app, KeyCode::Char('0'), ALT);
    assert!(app.side.focused());
    assert_eq!(press(&mut app, KeyCode::Char('2'), ALT), None);
    assert_eq!(app.side.current_id(), Some("diagrams"));
}
