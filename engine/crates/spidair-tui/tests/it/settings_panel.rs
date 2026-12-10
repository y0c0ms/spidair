//! The `/settings` panel over the chat: its frame at 120x40 and 80x24 (snapshots, the rows of a fixture with the host's
//! groups), and the keys: the groups and the settings, a change sent to the host under its key while the panel stays
//! open, a number typed and checked, the filter, Tab between the lists, and Esc closing it.

use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use insta::assert_snapshot;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Value, json};
use spidair_tui::Theme;
use spidair_tui::app::{App, AppCommand, UiRequest};
use spidair_tui::commands::CommandData;
use spidair_tui::settings::{RowKind, SaveKey, SettingRow};

/// The host's rows, one or two per group, with the values the host reads when the file is absent.
fn row(group: &str, id: &str, label: &str, kind: RowKind, value: Value) -> SettingRow {
    SettingRow {
        id: id.into(),
        group: group.into(),
        label: label.into(),
        kind,
        value,
        help: format!("About {label}."),
        warn: None,
        save: Some(SaveKey::Setting {
            path: id.split('.').map(str::to_owned).collect(),
        }),
    }
}

fn choice(list: &[&str]) -> RowKind {
    RowKind::Choice(list.iter().map(|item| (*item).to_owned()).collect())
}

fn sample_rows() -> Vec<SettingRow> {
    let number = |min: f64, max: Option<f64>| RowKind::Number {
        min: Some(min),
        max,
        step: 5.0,
    };
    vec![
        row(
            "View",
            "tui.bootAnimation",
            "Boot animation",
            RowKind::Toggle,
            json!(true),
        ),
        row(
            "Model",
            "defaultThinkingLevel",
            "Thinking level of new sessions",
            choice(&["off", "minimal", "low", "medium", "high", "xhigh", "max"]),
            json!("medium"),
        ),
        row(
            "Prompt",
            "workspaceBrief.enabled",
            "Workspace brief",
            RowKind::Toggle,
            json!(false),
        ),
        row(
            "Side panel",
            "panel.maxWidthPct",
            "Diagram width, % of the terminal",
            number(1.0, Some(100.0)),
            json!(60),
        ),
        row(
            "Side panel",
            "panel.images",
            "Images",
            choice(&["auto", "on", "off"]),
            json!("auto"),
        ),
        row(
            "Side panel",
            "panel.autoOpenBrowser",
            "Browser opens by itself",
            RowKind::Toggle,
            json!(true),
        ),
        row(
            "Paste file",
            "paste-file.enabled",
            "Paste file",
            RowKind::Toggle,
            json!(true),
        ),
        row(
            "Paste file",
            "paste-file.ask",
            "Ask before saving a paste",
            RowKind::Toggle,
            json!(true),
        ),
        row(
            "Paste file",
            "paste-file.minLines",
            "Lines before a paste is a file",
            number(1.0, None),
            json!(25),
        ),
        row(
            "Approval",
            "approval.mode",
            "Tool approval mode",
            choice(&["ask", "cached", "write", "yolo"]),
            json!("yolo"),
        ),
    ]
}

fn app_with(settings: Vec<SettingRow>) -> App {
    let mut app = App::new(Theme::default());
    let data = CommandData {
        settings,
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    app
}

fn press(app: &mut App, code: KeyCode) -> Option<AppCommand> {
    key(app, code, KeyModifiers::NONE)
}

fn key(app: &mut App, code: KeyCode, modifiers: KeyModifiers) -> Option<AppCommand> {
    app.handle_terminal(Event::Key(KeyEvent::new(code, modifiers)), Instant::now())
}

/// Types `text`, one key per character; the panel takes each one and sends nothing.
fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        assert_eq!(press(app, KeyCode::Char(c)), None, "typing {c}");
    }
}

/// The screen as text, trailing blanks trimmed.
fn screen(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| app.draw(f)).unwrap();
    let buf = term.backend().buffer();
    let rows: Vec<String> = (0..height)
        .map(|y| {
            let row: String = (0..width).map(|x| buf[(x, y)].symbol()).collect();
            row.trim_end().to_owned()
        })
        .collect();
    rows.join("\n")
}

fn save(path: &[&str], value: Value) -> AppCommand {
    AppCommand::SaveSetting {
        save: SaveKey::Setting {
            path: path.iter().map(|key| (*key).to_owned()).collect(),
        },
        value,
    }
}

#[test]
fn the_panel_is_drawn_at_120_by_40() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    assert_snapshot!(screen(&mut app, 120, 40));
}

#[test]
fn the_panel_is_drawn_at_80_by_24() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    assert_snapshot!(screen(&mut app, 80, 24));
}

/// Types `/settings` and Enter: the panel opens.
fn press_slash_settings(app: &mut App) {
    type_text(app, "/settings");
    assert_eq!(press(app, KeyCode::Enter), None);
    assert!(app.overlay_open(), "/settings opens the panel");
}

#[test]
fn the_panel_has_its_title_and_hint_and_the_first_group_listed() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("Settings"), "{text}");
    assert!(text.contains("saved to settings.json"), "{text}");
    assert!(
        text.contains("↑↓ move · ←→ pane / change value · enter toggle · type to filter · esc close"),
        "{text}"
    );
    assert!(text.contains("Boot animation"), "the first group's settings: {text}");
    assert!(
        !text.contains("Images"),
        "the other groups' settings are not listed: {text}"
    );
}

#[test]
fn down_moves_to_the_next_group_and_its_settings_show() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    press(&mut app, KeyCode::Down);
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("Thinking level of new sessions"), "{text}");
    assert!(!text.contains("Boot animation"), "{text}");
    press(&mut app, KeyCode::Down);
    assert!(screen(&mut app, 120, 40).contains("Workspace brief"));
    press(&mut app, KeyCode::Down);
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("Diagram width"), "the side panel: {text}");
    assert!(text.contains("Browser opens by itself"), "{text}");
}

#[test]
fn enter_on_a_toggle_sends_its_key_and_the_panel_stays_open() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    press(&mut app, KeyCode::Right);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(save(&["tui", "bootAnimation"], json!(false)))
    );
    assert!(app.overlay_open(), "a change keeps the panel open");
    assert!(screen(&mut app, 120, 40).contains("off"), "the row shows the new value");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(save(&["tui", "bootAnimation"], json!(true))),
        "the second Enter flips it back"
    );
}

#[test]
fn right_cycles_a_choice_and_the_host_gets_the_new_value() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    // medium is the value: right goes forward to high, left goes back twice.
    assert_eq!(
        press(&mut app, KeyCode::Right),
        Some(save(&["defaultThinkingLevel"], json!("high")))
    );
    assert_eq!(
        press(&mut app, KeyCode::Left),
        Some(save(&["defaultThinkingLevel"], json!("medium")))
    );
    assert_eq!(
        press(&mut app, KeyCode::Left),
        Some(save(&["defaultThinkingLevel"], json!("low"))),
        "left goes back"
    );
}

#[test]
fn a_number_is_typed_and_saved_and_a_bad_one_is_refused() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    assert_eq!(press(&mut app, KeyCode::Enter), None, "Enter opens the edit");
    type_text(&mut app, "150");
    assert_eq!(press(&mut app, KeyCode::Enter), None, "150 is over 100: refused");
    assert!(screen(&mut app, 120, 40).contains("must be a number from 1 to 100"));
    for _ in 0..3 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "40");
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(save(&["panel", "maxWidthPct"], json!(40)))
    );
    assert!(app.overlay_open());
}

#[test]
fn esc_in_a_number_edit_cancels_the_edit_and_esc_closes_the_panel() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "7");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(app.overlay_open(), "Esc in an edit only cancels it");
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.overlay_open(), "the next Esc closes the panel");
}

#[test]
fn typing_filters_the_settings_and_tab_moves_between_the_lists() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    type_text(&mut app, "IMAG");
    let text = screen(&mut app, 120, 40);
    assert!(text.contains("filter: IMAG"), "{text}");
    assert!(!text.contains("Boot animation"), "{text}");
    assert!(
        text.contains("Images"),
        "the group with the match is highlighted:\n{text}"
    );
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    for _ in 0..8 {
        press(&mut app, KeyCode::Up);
    }
    assert!(screen(&mut app, 120, 40).contains("Boot animation"));
    // Tab moves to the settings: Enter toggles the one in View. Tab back: Enter on the groups only moves focus.
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        Some(save(&["tui", "bootAnimation"], json!(false)))
    );
    press(&mut app, KeyCode::Tab);
    assert_eq!(
        press(&mut app, KeyCode::Enter),
        None,
        "Enter on the group list only moves focus"
    );
    assert!(app.overlay_open());
}

#[test]
fn esc_closes_the_panel_and_nothing_is_saved() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    assert_eq!(press(&mut app, KeyCode::Esc), None);
    assert!(!app.overlay_open());
}

#[test]
fn ctrl_keys_are_not_typed_into_the_filter() {
    let mut app = app_with(sample_rows());
    press_slash_settings(&mut app);
    assert_eq!(key(&mut app, KeyCode::Char('x'), KeyModifiers::CONTROL), None);
    assert!(
        screen(&mut app, 120, 40).contains("filter: _"),
        "{}",
        screen(&mut app, 120, 40)
    );
}
