//! Each key's effect through the app: the command it sends, the dialog it opens, the status line it shows, the transcript
//! it moves. Timing (double Esc, Ctrl+C) runs on explicit clocks; the user's `keybindings.json` is applied with
//! `App::set_keybindings`.

use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::{CommandData, ModelInfo};
use spidair_tui::footer::FooterData;
use spidair_tui::keys::Keymap;
use spidair_tui::source::demo_script;
use spidair_types::{AgentEvent, ThinkingLevel};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

fn press(app: &mut App, code: KeyCode, mods: KeyModifiers, now: Instant) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, mods)), now)
}

fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c), NONE, now), None, "typing {c}");
    }
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// An app after the demo run, all text revealed; returns it and the time after the run.
fn demo_app() -> (App, Instant) {
    let mut app = App::new(Theme::default());
    let mut now = Instant::now();
    for (pause, ev) in demo_script() {
        now += pause;
        app.handle_agent(&ev, now);
    }
    now += Duration::from_secs(5);
    app.tick(now);
    app.handle_ui(
        UiRequest::SetFooterData(Box::new(FooterData {
            cwd: "~/src/spidair".into(),
            model: Some("claude-demo".into()),
            ..FooterData::default()
        })),
        now,
    );
    (app, now)
}

fn model(id: &str) -> ModelInfo {
    ModelInfo {
        provider: "p".into(),
        id: id.into(),
        label: format!("{id} name"),
        ..ModelInfo::default()
    }
}

/// An app whose host offers `ids`, with the first one in use.
fn app_with_models(ids: &[&str], now: Instant) -> App {
    let mut app = App::new(Theme::default());
    let data = CommandData {
        models: ids.iter().map(|id| model(id)).collect(),
        cycle_models: ids.iter().map(|id| model(id)).collect(),
        current_model: ids.first().map(|id| model(id)),
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), now);
    app
}

fn set_model(id: &str) -> AppCommand {
    AppCommand::SetModel {
        provider: "p".into(),
        model_id: id.into(),
    }
}

#[test]
fn escape_aborts_a_running_turn_and_does_nothing_while_idle() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    assert_eq!(press(&mut app, KeyCode::Esc, NONE, now), None, "idle: nothing to abort");
    app.handle_agent(&AgentEvent::AgentStart, now);
    assert_eq!(
        press(&mut app, KeyCode::Esc, NONE, now),
        Some(AppCommand::InterruptTools),
        "the first Esc interrupts the tool and shows the stop hint"
    );
    assert_eq!(press(&mut app, KeyCode::Esc, NONE, now), Some(AppCommand::Abort));
}

#[test]
fn double_escape_on_an_empty_editor_opens_tree_within_500_ms_only() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    let later = t0 + Duration::from_secs(10);
    // /tree is a command now (origin/engine/tui-commands), so the pair answers AppCommand::Tree, not a notice.
    let asks_tree = |app: &mut App, at: Instant| {
        app.tick(later);
        let command = press(app, KeyCode::Esc, NONE, at);
        app.tick(at + Duration::from_millis(1));
        command == Some(AppCommand::Tree)
    };
    assert!(!asks_tree(&mut app, t0), "a first Esc only arms it");
    assert!(
        asks_tree(&mut app, t0 + Duration::from_millis(499)),
        "a second within 500 ms"
    );
    // The pair is spent: the next Esc is a first one again, though still within 500 ms of the first.
    assert!(!asks_tree(&mut app, t0 + Duration::from_millis(499)));
    // Exactly 500 ms after the armed Esc is too late: the window is strict.
    assert!(!asks_tree(&mut app, t0 + Duration::from_millis(999)));
}

#[test]
fn double_escape_needs_an_empty_editor() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    type_text(&mut app, "draft", t0);
    assert_eq!(press(&mut app, KeyCode::Esc, NONE, t0), None);
    assert_eq!(
        press(&mut app, KeyCode::Esc, NONE, t0),
        None,
        "no /tree with a draft in the editor"
    );
    assert_eq!(app.editor_mut().text(), "draft", "Esc does not clear the editor");
}

#[test]
fn ctrl_p_and_shift_ctrl_p_no_longer_switch_the_model() {
    let now = Instant::now();
    let mut app = app_with_models(&["a", "b", "c"], now);
    // Ctrl+P opens the Files tab's search (no command for the host); Ctrl+Shift+P is unbound. Models change on /model and Ctrl+L.
    assert_eq!(press(&mut app, KeyCode::Char('p'), CTRL, now), None);
    assert_eq!(press(&mut app, KeyCode::Char('P'), CTRL | SHIFT, now), None);
    // Ctrl+P took the keys off the prompt: press Ctrl+Shift+P on the prompt's own keys too.
    let mut app = app_with_models(&["a", "b", "c"], now);
    assert_eq!(press(&mut app, KeyCode::Char('P'), CTRL | SHIFT, now), None);
}

#[test]
fn ctrl_p_with_one_model_sends_nothing_and_says_nothing() {
    let now = Instant::now();
    let mut app = app_with_models(&["only"], now);
    assert_eq!(press(&mut app, KeyCode::Char('p'), CTRL, now), None);
    assert!(!screen(&mut app, 80, 12).contains("Only one model available"));
}

#[test]
fn ctrl_l_opens_the_model_panel_and_the_choice_switches() {
    let now = Instant::now();
    let mut app = app_with_models(&["a", "b"], now);
    assert_eq!(press(&mut app, KeyCode::Char('l'), CTRL, now), None);
    assert!(app.overlay_open(), "the model panel is open");
    // One provider, two models: Enter moves into its models, Down picks the second, Enter switches.
    press(&mut app, KeyCode::Enter, NONE, now);
    press(&mut app, KeyCode::Down, NONE, now);
    assert_eq!(press(&mut app, KeyCode::Enter, NONE, now), Some(set_model("b")));
    assert!(!app.overlay_open());
}

#[test]
fn ctrl_o_and_ctrl_t_show_their_status_line() {
    let (mut app, now) = demo_app();
    press(&mut app, KeyCode::Char('o'), CTRL, now);
    assert!(screen(&mut app, 100, 30).contains("Tool output: expanded"));
    press(&mut app, KeyCode::Char('t'), CTRL, now);
    assert!(screen(&mut app, 100, 30).contains("Thinking blocks: visible"));
}

#[test]
fn ctrl_g_asks_for_the_external_editor() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "draft", now);
    assert_eq!(
        press(&mut app, KeyCode::Char('g'), CTRL, now),
        Some(AppCommand::ExternalEditor)
    );
    assert_eq!(
        app.editor_mut().text(),
        "draft",
        "the app does not touch the text itself"
    );
}

#[test]
fn ctrl_c_quits_only_after_the_second_press_and_never_aborts() {
    let mut app = App::new(Theme::default());
    let t0 = Instant::now();
    app.handle_agent(&AgentEvent::AgentStart, t0);
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, t0), None);
    assert!(!app.should_quit());
    let second = t0 + Duration::from_millis(1999);
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL, second),
        Some(AppCommand::Quit)
    );
}

#[test]
fn page_keys_ctrl_end_and_shift_arrows_move_the_transcript() {
    let (mut app, now) = demo_app();
    // The side column is hidden: this test is about the transcript, and the side panel loads things (a scan of the
    // working directory, an image) that may land between two frames; on a slower or differently laid out machine
    // that made the two screens differ (node00win, 2026-12-08).
    press(&mut app, KeyCode::Char('\\'), KeyModifiers::ALT, now);
    let bottom = screen(&mut app, 100, 30);
    for (code, mods, label) in [
        (KeyCode::PageUp, NONE, "pageUp"),
        (KeyCode::PageUp, CTRL, "ctrl+pageUp"),
    ] {
        press(&mut app, code, mods, now);
        assert_ne!(screen(&mut app, 100, 30), bottom, "{label} scrolls up");
        press(&mut app, KeyCode::End, CTRL, now);
        assert_eq!(screen(&mut app, 100, 30), bottom, "ctrl+end jumps back");
    }
    press(&mut app, KeyCode::PageUp, NONE, now);
    press(&mut app, KeyCode::PageDown, NONE, now);
    assert_eq!(screen(&mut app, 100, 30), bottom, "pageDown returns to the bottom");
    press(&mut app, KeyCode::Up, SHIFT, now);
    assert_ne!(screen(&mut app, 100, 30), bottom, "shift+up scrolls a line");
    press(&mut app, KeyCode::Down, SHIFT, now);
    assert_eq!(screen(&mut app, 100, 30), bottom, "shift+down scrolls back");
}

#[test]
fn a_user_override_replaces_the_default_key() {
    let (mut app, now) = demo_app();
    app.set_keybindings(Keymap::from_json(r#"{ "app.tools.expand": "ctrl+x" }"#), now);
    assert_eq!(press(&mut app, KeyCode::Char('x'), CTRL, now), None);
    assert!(screen(&mut app, 100, 30).contains("Tool output: expanded"));
    let before = app.editor_mut().text();
    press(&mut app, KeyCode::Char('o'), CTRL, now);
    assert_eq!(app.editor_mut().text(), before, "ctrl+o types nothing");
    let shown = screen(&mut app, 100, 30);
    assert!(
        shown.contains("Tool output: expanded") && !shown.contains("Tool output: collapsed"),
        "ctrl+o is no longer bound:\n{shown}"
    );
}

#[test]
fn an_unbound_action_does_nothing_on_its_key() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    app.set_keybindings(Keymap::from_json(r#"{ "app.clear": [] }"#), now);
    assert_eq!(press(&mut app, KeyCode::Char('c'), CTRL, now), None);
    assert_eq!(
        press(&mut app, KeyCode::Char('c'), CTRL, now),
        None,
        "two presses no longer quit"
    );
    assert!(!app.should_quit());
}

#[test]
fn the_keybindings_file_notices_show_when_it_is_applied() {
    let (mut app, now) = demo_app();
    app.set_keybindings(
        Keymap::from_json(r#"{ "app.tools.expand": "ctrl+cc", "app.nope": "ctrl+x" }"#),
        now,
    );
    let shown = screen(&mut app, 200, 30);
    assert!(
        shown.contains("keybindings.json: app.tools.expand: invalid key id"),
        "{shown}"
    );
    assert!(shown.contains("unknown action app.nope"), "{shown}");
    // The entries that were ignored keep their defaults.
    press(&mut app, KeyCode::Char('o'), CTRL, now);
    assert!(screen(&mut app, 100, 30).contains("Tool output: expanded"));
}

#[test]
fn hotkeys_lists_every_binding_in_a_read_only_list() {
    let mut app = App::new(Theme::default());
    let now = Instant::now();
    type_text(&mut app, "/hotkeys", now);
    assert_eq!(press(&mut app, KeyCode::Enter, NONE, now), None, "nothing is sent");
    assert_eq!(app.dialogs(), 1);
    let shown = screen(&mut app, 100, 30);
    assert!(shown.contains("Keyboard shortcuts"), "{shown}");
    assert!(
        shown.contains("ctrl+o") && shown.contains("Expand or collapse tool output"),
        "{shown}"
    );
    // The end of the list: the last panel key's row and the last known clash.
    press(&mut app, KeyCode::End, NONE, now);
    let end = screen(&mut app, 100, 30);
    assert!(end.contains("Todo: the keys to the agent's list, and back"), "{end}");
    assert!(
        end.contains("Alt+\\ (side panel) is rebindable as app.sidePanel.toggle"),
        "{end}"
    );
    assert_eq!(
        press(&mut app, KeyCode::Enter, NONE, now),
        None,
        "choosing a row sends nothing"
    );
    assert_eq!(app.dialogs(), 0);
}

/// The thinking level the prompt frame shows.
#[expect(clippy::expect_used, reason = "test helpers: a failure should fail the test loudly")]
fn shown_level(app: &mut App) -> String {
    let text = screen(app, 100, 30);
    let row = text
        .lines()
        .find(|l| l.contains("claude-demo"))
        .expect("the frame's model");
    let after = row.split("claude-demo ").nth(1).expect("the level follows the model");
    after
        .split_whitespace()
        .find_map(|word| word.parse::<ThinkingLevel>().ok())
        .expect("a level")
        .as_str()
        .to_owned()
}

/// Issue #87: the frame shows the next level on the key press, before the host has answered, and the host has the last
/// word (it refuses the change, or asks first).
#[test]
fn shift_tab_shows_the_level_at_once_and_the_host_corrects_it() {
    let (mut app, now) = demo_app();
    let footer = |level: &str| {
        UiRequest::SetFooterData(Box::new(FooterData {
            cwd: "~/src/spidair".into(),
            model: Some("claude-demo".into()),
            thinking_level: Some(level.into()),
            ..FooterData::default()
        }))
    };
    let data = |level: &str| {
        UiRequest::SetCommandData(Box::new(CommandData {
            thinking: Some(level.into()),
            thinking_levels: vec![ThinkingLevel::Low, ThinkingLevel::Medium, ThinkingLevel::High],
            ..CommandData::default()
        }))
    };
    app.handle_ui(footer("low"), now);
    app.handle_ui(data("low"), now);
    assert_eq!(shown_level(&mut app), "low");
    // Two presses with no answer in between: each moves on from what is shown.
    for level in [ThinkingLevel::Medium, ThinkingLevel::High] {
        assert_eq!(
            press(&mut app, KeyCode::BackTab, SHIFT, now),
            Some(AppCommand::SetThinking(level))
        );
        assert_eq!(shown_level(&mut app), level.as_str(), "no host answer needed");
    }
    app.handle_ui(footer("low"), now);
    app.handle_ui(data("low"), now);
    assert_eq!(shown_level(&mut app), "low", "refused: the level in force is back");
    assert_eq!(
        press(&mut app, KeyCode::BackTab, SHIFT, now),
        Some(AppCommand::SetThinking(ThinkingLevel::Medium)),
        "the next press goes on from the level in force"
    );
}

/// Super+C or Super+V that the terminal passes on (kitty's keyboard protocol) is a chord, not the letter: it used to type
/// `c` and `v` into the prompt.
#[test]
fn a_super_chord_types_nothing() {
    for modifier in [KeyModifiers::SUPER, KeyModifiers::HYPER, KeyModifiers::META] {
        let mut app = App::new(Theme::default());
        let now = Instant::now();
        type_text(&mut app, "ab", now);
        assert_eq!(press(&mut app, KeyCode::Char('c'), modifier, now), None);
        assert_eq!(press(&mut app, KeyCode::Char('V'), modifier | SHIFT, now), None);
        assert_eq!(app.editor_mut().text(), "ab", "{modifier:?}");
    }
}

/// A Super chord the user bound in `keybindings.json` still runs its action.
#[test]
fn a_bound_super_chord_runs_its_action() {
    let mut app = App::new(Theme::default());
    app.set_keybindings(
        Keymap::from_json(r#"{"app.editor.external": "super+g"}"#),
        Instant::now(),
    );
    let sent = press(&mut app, KeyCode::Char('g'), KeyModifiers::SUPER, Instant::now());
    assert_eq!(sent, Some(AppCommand::ExternalEditor));
}
