//! Slash commands driven through the app: the completion list, Tab/Enter/Up/Down/Esc, the submit hook, and unknown
//! input (sent to the agent as Pi does).

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::{CommandData, ModelInfo};

/// Draws `app` on a `width` x `height` test terminal; returns the screen as text, trailing blanks trimmed.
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

fn press(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now())
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c), KeyModifiers::NONE), None, "typing {c}");
    }
}

fn enter(app: &mut App) -> Option<AppCommand> {
    press(app, KeyCode::Enter, KeyModifiers::NONE)
}

fn text(app: &mut App) -> String {
    app.editor_mut().text()
}

const NONE: KeyModifiers = KeyModifiers::NONE;

fn list_row(screen: &[String]) -> Option<usize> {
    screen.iter().position(|row| row.starts_with("→ "))
}

#[test]
fn slash_quit_enter_quits() {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "/quit");
    assert_eq!(enter(&mut app), Some(AppCommand::Quit));
    assert!(app.should_quit());
}

#[test]
fn slash_quit_with_arguments_is_a_prompt_not_a_quit() {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "/quit now");
    assert_eq!(enter(&mut app), Some(AppCommand::Prompt("/quit now".into())));
    assert!(!app.should_quit());
}

#[test]
fn unknown_slash_input_goes_to_the_agent_as_pi_does() {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "/nope x");
    assert_eq!(enter(&mut app), Some(AppCommand::Prompt("/nope x".into())));
    assert!(!app.should_quit());
}

#[test]
fn slash_alone_is_a_prompt() {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "/");
    // The list is open: Enter runs the highlighted command, so Esc first to send a bare slash.
    assert_eq!(press(&mut app, KeyCode::Esc, NONE), None);
    assert_eq!(enter(&mut app), Some(AppCommand::Prompt("/".into())));
}

#[test]
fn typing_slash_shows_the_list_above_the_editor() {
    let mut app = App::new(Theme::default());
    let before = screen(&mut app, 60, 12);
    assert!(list_row(&before).is_none());
    type_text(&mut app, "/");
    let shown = screen(&mut app, 60, 12);
    let row = list_row(&shown).expect("list shown");
    assert!(shown[row].starts_with("→ settings"), "{}", shown[row]);
    assert!(shown[row].ends_with("Open settings menu"), "{}", shown[row]);
    // the editor's top edge comes right after the list: five rows and the "(1/18)" count. The prompt frame's edge is
    // Node's rounded corner (`╭─ model › …`), so the edge is checked by its corner.
    assert!(shown[row + 6].starts_with("╭─"), "{shown:?}");
}

#[test]
fn list_follows_the_name_and_closes_on_space() {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "/zz");
    assert!(list_row(&screen(&mut app, 60, 12)).is_none());
    press(&mut app, KeyCode::Backspace, NONE);
    press(&mut app, KeyCode::Backspace, NONE);
    type_text(&mut app, "q");
    assert!(list_row(&screen(&mut app, 60, 12)).is_some());
    type_text(&mut app, " ");
    assert!(list_row(&screen(&mut app, 60, 12)).is_none());
}

#[test]
fn tab_fills_the_highlighted_name_and_does_not_submit() {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "/q");
    assert_eq!(press(&mut app, KeyCode::Tab, NONE), None);
    assert_eq!(text(&mut app), "/quit ");
    assert!(list_row(&screen(&mut app, 60, 12)).is_none());
    assert!(!app.should_quit());
}

#[test]
fn enter_on_the_list_submits_the_highlighted_name() {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "/qu");
    assert_eq!(enter(&mut app), Some(AppCommand::Quit));
    assert!(app.should_quit());
}

#[test]
fn esc_hides_the_list_without_aborting_a_run() {
    let mut app = App::new(Theme::default());
    app.handle_agent(&spidair_types::AgentEvent::AgentStart, Instant::now());
    assert!(app.is_running());
    type_text(&mut app, "/");
    assert_eq!(press(&mut app, KeyCode::Esc, NONE), None, "Esc closes the list");
    assert!(list_row(&screen(&mut app, 60, 12)).is_none());
    // The list's `/` is still in the editor: an abort needs an empty prompt.
    press(&mut app, KeyCode::Backspace, NONE);
    assert_eq!(
        press(&mut app, KeyCode::Esc, NONE),
        Some(AppCommand::InterruptTools),
        "the first Esc at the prompt interrupts the tool and shows the stop hint"
    );
    assert_eq!(press(&mut app, KeyCode::Esc, NONE), Some(AppCommand::Abort));
}

#[test]
fn up_and_down_move_the_highlight_only_while_the_list_shows() {
    let mut app = App::new(Theme::default());
    type_text(&mut app, "hi");
    assert_eq!(enter(&mut app), Some(AppCommand::Prompt("hi".into())));
    // no list: Up recalls the history entry
    press(&mut app, KeyCode::Up, NONE);
    assert_eq!(text(&mut app), "hi");
    press(&mut app, KeyCode::End, NONE);
    press(&mut app, KeyCode::Backspace, NONE);
    press(&mut app, KeyCode::Backspace, NONE);
    assert_eq!(text(&mut app), "");
    // list open: Up and Down wrap on the list, the editor keeps its text
    type_text(&mut app, "/");
    let highlighted = |app: &mut App| {
        let shown = screen(app, 60, 12);
        let row = list_row(&shown).expect("list shown");
        shown[row].split_whitespace().nth(1).unwrap().to_owned()
    };
    press(&mut app, KeyCode::Up, NONE);
    assert_eq!(highlighted(&mut app), "edit");
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(highlighted(&mut app), "settings");
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(highlighted(&mut app), "model");
    assert_eq!(text(&mut app), "/");
}

#[test]
fn dialogs_keep_their_keys() {
    let mut app = App::new(Theme::default());
    let (tx, _rx) = tokio::sync::oneshot::channel();
    app.handle_ui(
        UiRequest::Select {
            title: "Pick".into(),
            items: vec!["a".into(), "b".into()],
            reply: tx,
        },
        Instant::now(),
    );
    type_text(&mut app, "/");
    // the dialog is in front: the list is not drawn, and Esc cancels the dialog, not the list
    let shown = screen(&mut app, 60, 12);
    assert!(list_row(&shown).is_none(), "{shown:?}");
    assert_eq!(press(&mut app, KeyCode::Esc, NONE), None);
    assert_eq!(app.dialogs(), 0);
}

#[test]
fn command_data_is_accepted_and_does_not_change_quit() {
    let mut app = App::new(Theme::default());
    let data = CommandData {
        models: vec![ModelInfo {
            provider: "anthropic".into(),
            id: "claude-sonnet-4".into(),
            ..ModelInfo::default()
        }],
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    // With a model in the data /model opens its panel.
    type_text(&mut app, "/model");
    assert_eq!(enter(&mut app), None);
    assert!(app.overlay_open());
    assert_eq!(press(&mut app, KeyCode::Esc, NONE), None);
    assert!(!app.overlay_open());
    type_text(&mut app, "/quit");
    assert_eq!(enter(&mut app), Some(AppCommand::Quit));
}

/// Shift+Enter is a newline with the command list open too: it used to run the highlighted command.
#[test]
fn shift_enter_with_the_list_open_is_a_newline() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    for c in "/plan".chars() {
        app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)), now);
    }
    let sent = app.handle_terminal(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)), now);
    assert_eq!(sent, None);
    assert_eq!(app.editor_mut().text(), "/plan\n");
}

/// Down walks the history past a command: the command list used to open on the recalled `/hotkeys` and take the key, so
/// the newer prompts and the draft could not be reached.
#[test]
fn down_in_the_history_walks_past_a_command() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    for entry in ["one", "/hotkeys", "two"] {
        app.editor_mut().history_mut().add(entry);
    }
    let mut seen = Vec::new();
    for code in [
        KeyCode::Up,
        KeyCode::Up,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::Down,
        KeyCode::Down,
    ] {
        app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), now);
        seen.push(app.editor_mut().text());
    }
    assert_eq!(seen, ["two", "/hotkeys", "one", "/hotkeys", "two", ""]);
}
