//! Esc and the keys' owner through the app: Esc goes back toward the prompt from any depth and never stops a run in the
//! press that moves the keys; only the second Esc at the prompt, on an empty editor, within a second stops it. A `/`
//! typed in the side column goes to the prompt unless the column's filter takes it. The prompt frame names who holds the
//! keys. Timing runs on explicit clocks.

use spidair_tui::app::UiRequest;
use spidair_types::Message;
use spidair_types::UserMessage;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand};
use spidair_tui::theme::Token;
use spidair_types::AgentEvent;

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;
const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;

fn press_at(app: &mut App, code: KeyCode, mods: KeyModifiers, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), now)
}

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) -> Option<AppCommand> {
    press_at(app, code, mods, Instant::now())
}

fn esc(app: &mut App, now: Instant) -> Option<AppCommand> {
    press_at(app, KeyCode::Esc, NONE, now)
}

fn typed(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        assert_eq!(press_at(app, KeyCode::Char(c), NONE, now), None, "typing {c}");
    }
}

/// Alt+`c`: a side panel key (alt+4 is the Git tab, alt+3 Files, alt+1 Agents). The app takes the side keys once it has
/// drawn a frame, so the frame is drawn first, as a terminal does.
fn alt(app: &mut App, c: char) {
    draw(app);
    press(app, KeyCode::Char(c), ALT);
}

/// The buffer of a drawn frame.
fn draw(app: &mut App) -> ratatui::buffer::Buffer {
    let mut term = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    term.draw(|f| app.draw(f)).expect("draw");
    term.backend().buffer().clone()
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App) -> String {
    let buf = draw(app);
    (0..HEIGHT)
        .map(|y| {
            let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The first cell of `needle` on screen, as `(x, y)`.
fn find(app: &mut App, needle: &str) -> Option<(u16, u16)> {
    let buf = draw(app);
    (0..HEIGHT).find_map(|y| {
        let row: String = (0..WIDTH).map(|x| buf[(x, y)].symbol()).collect();
        let byte = row.find(needle)?;
        let x = u16::try_from(row[..byte].chars().count()).ok()?;
        Some((x, y))
    })
}

fn running_app() -> App {
    let mut app = App::new(Theme::default());
    app.handle_agent(&AgentEvent::AgentStart, Instant::now());
    assert!(app.is_running());
    app
}

#[test]
fn the_incident_three_escapes_leave_the_git_filter_and_the_panel_without_stopping_the_run() {
    let mut app = running_app();
    let now = Instant::now();
    alt(&mut app, '4');
    assert!(app.side().focused(), "alt+4 gives the side column the keys");
    // The Git list's `/` opens its filter; the letters after it are the filter's.
    typed(&mut app, "/", now);
    typed(&mut app, "zq", now);
    assert!(screen(&mut app).contains("zq"), "the filter took the letters");

    assert_eq!(esc(&mut app, now), None, "esc 1 leaves the filter field");
    assert!(app.side().focused(), "the column keeps the keys after the field");
    assert_eq!(esc(&mut app, now), None, "esc 2 moves the keys to the prompt");
    assert!(!app.side().focused(), "esc 2 gave the keys back");
    assert_eq!(
        esc(&mut app, now),
        None,
        "esc 3 is the prompt's first: it arms the stop and aborts nothing"
    );
    assert!(app.is_running(), "the run goes on");
    assert!(
        screen(&mut app).contains("esc again to stop the run"),
        "the frame says what the next esc does"
    );
    assert_eq!(
        esc(&mut app, now),
        Some(AppCommand::Abort),
        "a second esc at the prompt within a second stops it"
    );
}

#[test]
fn a_second_escape_after_the_window_only_arms_the_stop_again() {
    let mut app = running_app();
    let start = Instant::now();
    assert_eq!(esc(&mut app, start), None);
    let late = start + Duration::from_millis(1200);
    assert_eq!(esc(&mut app, late), None, "1.2 s later is a first press again");
    let soon = late + Duration::from_millis(300);
    assert_eq!(esc(&mut app, soon), Some(AppCommand::Abort));
}

#[test]
fn the_stop_hint_leaves_the_frame_after_its_window() {
    let mut app = running_app();
    let now = Instant::now();
    assert_eq!(esc(&mut app, now), None);
    assert!(screen(&mut app).contains("esc again to stop the run"));
    app.tick(now + Duration::from_millis(1100));
    assert!(
        !screen(&mut app).contains("esc again to stop the run"),
        "the hint expired"
    );
}

#[test]
fn escape_with_text_in_the_prompt_does_not_stop_the_run() {
    let mut app = running_app();
    let now = Instant::now();
    typed(&mut app, "draft", now);
    assert_eq!(esc(&mut app, now), None);
    assert_eq!(esc(&mut app, now), None, "an editor with text keeps the run");
    assert!(app.is_running());
    assert_eq!(app.editor_mut().text(), "draft");
}

#[test]
fn ctrl_c_does_not_stop_the_run_it_only_arms_quit() {
    let mut app = running_app();
    let now = Instant::now();
    assert_eq!(
        press_at(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL, now),
        None,
        "the first ctrl+c keeps the run"
    );
    assert!(app.is_running());
    assert!(!app.should_quit());
    assert_eq!(
        press_at(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL, now),
        Some(AppCommand::Quit),
        "a second ctrl+c quits, as before"
    );
}

#[test]
fn escape_closes_a_dialog_and_the_next_escapes_still_need_two_presses() {
    let mut app = running_app();
    let now = Instant::now();
    typed(&mut app, "/hotkeys", now);
    assert_eq!(
        press_at(&mut app, KeyCode::Enter, NONE, now),
        None,
        "/hotkeys opens its list"
    );
    assert_eq!(esc(&mut app, now), None, "esc closes the list, the run goes on");
    assert!(app.is_running());
    assert_eq!(esc(&mut app, now), None, "at the prompt, the first esc only arms");
    assert_eq!(esc(&mut app, now), Some(AppCommand::Abort));
}

#[test]
fn a_slash_and_a_command_name_in_the_git_list_go_to_the_prompt() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    alt(&mut app, '4');
    typed(&mut app, "/rename shelf", now);
    assert_eq!(app.editor_mut().text(), "/rename shelf", "the prompt has the text");
    assert!(!app.side().focused(), "the keys moved to the prompt");
    let shown = screen(&mut app);
    assert!(!shown.contains("keys:"), "the prompt has the keys again: {shown}");
}

#[test]
fn a_slash_in_the_git_list_without_a_command_name_opens_the_filter() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    alt(&mut app, '4');
    typed(&mut app, "/zq", now);
    assert_eq!(app.editor_mut().text(), "", "nothing went to the prompt");
    assert!(app.side().focused(), "the column keeps the keys");
    assert!(screen(&mut app).contains("zq"), "the filter took the text");
}

#[test]
fn a_slash_in_a_tab_without_a_filter_goes_to_the_prompt() {
    let mut app = App::new(Theme::default());
    leave_welcome(&mut app);
    let now = Instant::now();
    alt(&mut app, '1');
    assert!(app.side().focused());
    typed(&mut app, "/x", now);
    assert_eq!(app.editor_mut().text(), "/x");
    assert!(!app.side().focused(), "the prompt took the focus");
}

#[test]
fn the_owner_of_the_keys_is_named_on_the_prompt_frame_in_the_accent_colour() {
    let mut app = App::new(Theme::default());
    let theme = Theme::default();
    let at_rest = screen(&mut app);
    assert!(!at_rest.contains("keys:"), "no owner at rest: {at_rest}");
    alt(&mut app, '4');
    let shown = screen(&mut app);
    assert!(
        shown.contains("keys: side panel · Git"),
        "the frame names the Git tab: {shown}"
    );
    assert!(
        shown.contains("esc to prompt"),
        "the frame says how to get the keys back"
    );
    let (x, y) = find(&mut app, "keys:").expect("the owner is drawn");
    let fg = draw(&mut app)[(x, y)].fg;
    assert_eq!(fg, theme.color(Token::Accent), "the owner is in the accent colour");
    assert_ne!(fg, Color::Reset);
    press(&mut app, KeyCode::Esc, NONE);
    assert!(!screen(&mut app).contains("keys:"), "the owner goes with the keys");
}

/// A conversation is open: the welcome screen's alt+1 to alt+3 are the side tabs' keys again (they resume sessions on
/// the welcome).
fn leave_welcome(app: &mut App) {
    app.handle_ui(
        UiRequest::ReplaceTranscript(vec![AgentEvent::MessageEnd {
            message: Box::new(Message::User(UserMessage::new("hi".to_owned()))),
        }]),
        Instant::now(),
    );
}
