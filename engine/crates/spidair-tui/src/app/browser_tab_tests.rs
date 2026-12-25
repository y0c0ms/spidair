//! The Browser side tab is opt-in (`panel.browserTab`, off by default): not a default tab, so the `alt+N` numbers of the
//! others stay on the defaults; on, it is the last registered view, `alt+9` when it is the ninth; a saved tab of
//! `browser` falls back to Agents while it is off.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::App;
use crate::app::UiRequest;
use crate::panel::settings::PanelSettings;
use crate::theme::Theme;
use spidair_types::{AgentEvent, Message, UserMessage};

fn press_alt(app: &mut App, digit: char) {
    app.handle_terminal(
        Event::Key(KeyEvent::new(KeyCode::Char(digit), KeyModifiers::ALT)),
        Instant::now(),
    );
}

/// Draws once, so the side column lays out and the keys reach it.
fn draw(app: &mut App) {
    let mut term = Terminal::new(TestBackend::new(120, 40)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
}

/// A conversation is open, so the welcome screen's alt+1 to alt+3 are the side tabs' keys.
fn leave_welcome(app: &mut App) {
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hello".to_owned()))),
        }]),
        Instant::now(),
    );
}

fn with_browser_tab(on: bool) -> App {
    App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_browser_tab(on))
}

#[test]
fn the_browser_tab_is_not_a_default_tab() {
    let app = App::new(Theme::default());
    assert_eq!(
        app.side_view_ids(),
        [
            "agents", "diagrams", "files", "git", "notes", "todo", "jobs", "board", "settings"
        ],
        "the default tabs, in order, without the Browser tab"
    );
}

#[test]
fn the_setting_registers_the_browser_tab_after_the_built_in_ones_and_before_settings() {
    let app = with_browser_tab(true);
    assert_eq!(
        app.side_view_ids().last(),
        Some(&"settings"),
        "settings stays the last tab"
    );
    assert_eq!(app.side_view_ids()[8], "browser");
    assert_eq!(app.side_view_ids().len(), 10);
}

#[test]
fn alt_numbers_follow_the_visible_order_without_the_browser_tab() {
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    draw(&mut app);
    press_alt(&mut app, '3');
    assert_eq!(
        app.side.current_id(),
        Some("files"),
        "alt+3 is Files when Browser is off"
    );
    press_alt(&mut app, '4');
    assert_eq!(app.side.current_id(), Some("git"));
}

#[test]
fn alt_nine_is_the_browser_tab_when_the_setting_is_on() {
    let mut app = with_browser_tab(true);
    draw(&mut app);
    press_alt(&mut app, '9');
    assert_eq!(app.side.current_id(), Some("browser"));
}

#[test]
fn a_saved_browser_tab_falls_back_to_agents_while_it_is_off() {
    let mut app = App::new(Theme::default()).with_side_layout(false, Some("browser".to_owned()), Box::new(|_, _| {}));
    leave_welcome(&mut app);
    draw(&mut app);
    assert_eq!(app.side.current_id(), Some("agents"));
    press_alt(&mut app, '2');
    assert_eq!(app.side.current_id(), Some("diagrams"), "the keys still work");
}

#[test]
fn a_saved_browser_tab_opens_once_the_setting_turns_it_on() {
    let mut app = App::new(Theme::default()).with_side_layout(false, Some("browser".to_owned()), Box::new(|_, _| {}));
    app = app.with_panel_settings(PanelSettings::default().with_browser_tab(true));
    draw(&mut app);
    assert_eq!(app.side.current_id(), Some("browser"));
}
