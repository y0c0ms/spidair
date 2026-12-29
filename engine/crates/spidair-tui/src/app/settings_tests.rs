//! The Settings tab's saves through the app: a key on a row leaves as [`AppCommand::SaveSetting`] with the row's save key
//! (the session's, or the settings file's), and the tab keeps its cursor when the host sends the rows again. The tab's own
//! keys and screen are in `tests/it/settings_tab.rs`.

use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use serde_json::{Value, json};

use super::{App, AppCommand, UiRequest};
use crate::commands::CommandData;
use crate::panel::settings::PanelSettings;
use crate::panel::side::files::FilesView;
use crate::settings::{Button, RowKind, SaveKey, SessionKey, SettingRow, Tone, pins};
use crate::theme::{Theme, Token};

fn harness(id: &str, value: Value) -> SettingRow {
    SettingRow {
        section: crate::settings::Section::Harness,
        owner: None,
        id: id.into(),
        group: "View".into(),
        label: format!("About {id}"),
        kind: RowKind::Toggle,
        value,
        help: format!("About {id}."),
        warn: None,
        save: Some(SaveKey::Setting {
            path: id.split('.').map(str::to_owned).collect(),
        }),
    }
}

/// The host's rows: one Session row (the cache lifetime of the session), then two Harness rows.
fn rows() -> Vec<SettingRow> {
    vec![
        SettingRow {
            section: crate::settings::Section::Session,
            owner: None,
            id: "session.cacheRetention".into(),
            group: "Prompt cache".into(),
            label: "Cache lifetime (this session)".into(),
            kind: RowKind::Choice(vec!["long".into(), "short".into()]),
            value: json!("long"),
            help: "About the cache.".into(),
            warn: None,
            save: Some(SaveKey::Session {
                key: SessionKey::CacheRetention,
            }),
        },
        SettingRow {
            section: crate::settings::Section::Session,
            owner: None,
            id: "session.thinking".into(),
            group: "Model".into(),
            label: "Thinking level (this session)".into(),
            kind: RowKind::Choice(vec!["medium".into(), "high".into()]),
            value: json!("medium"),
            help: "About the thinking level.".into(),
            warn: None,
            save: Some(SaveKey::Session {
                key: SessionKey::Thinking,
            }),
        },
        harness("tui.bootAnimation", json!(true)),
        harness("panel.autoOpenBrowser", json!(true)),
    ]
}

/// An app with the host's rows, and the Settings tab open with its keys.
fn open_tab(settings: Vec<SettingRow>) -> App {
    let mut app = App::new(Theme::default()).with_panel_settings(PanelSettings::default().with_low_motion(true));
    let data = CommandData {
        settings,
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
    app.open_settings_tab();
    app
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_terminal(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), Instant::now());
}

/// The commands the last keys queued for the host.
fn sent(app: &mut App) -> Vec<AppCommand> {
    app.take_outbox()
}

/// The screen after a draw, for a test that reads the cells' styles.
fn drawn(app: &mut App, width: u16, height: u16) -> ratatui::buffer::Buffer {
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).expect("a test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    term.backend().buffer().clone()
}

/// The cell where `needle` starts on a drawn buffer.
fn cell_of(buf: &ratatui::buffer::Buffer, needle: &str) -> (u16, u16) {
    for y in 0..buf.area.height {
        let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect();
        if let Some((before, _)) = line.split_once(needle) {
            let x = before.chars().count();
            return (u16::try_from(x).expect("a column"), y);
        }
    }
    panic!("{needle} is on the screen");
}

/// A mouse event at a cell, without modifiers.
fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
    Event::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

#[test]
fn a_session_row_sends_a_session_save_and_the_tab_stays_open() {
    let mut app = open_tab(rows());
    // The cursor starts on the first row, the session cache lifetime: Enter moves it to short.
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut app),
        [AppCommand::SaveSetting {
            save: SaveKey::Session {
                key: SessionKey::CacheRetention,
            },
            value: json!("short"),
        }]
    );
    assert!(app.side().focused(), "a change keeps the tab focused");
}

#[test]
fn the_thinking_row_of_the_session_sends_a_session_save() {
    let mut app = open_tab(rows());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut app),
        [AppCommand::SaveSetting {
            save: SaveKey::Session {
                key: SessionKey::Thinking,
            },
            value: json!("high"),
        }]
    );
}

#[test]
fn a_harness_row_sends_a_settings_json_save() {
    let mut app = open_tab(rows());
    // Two rows down is the boot animation: Enter flips it.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut app),
        [AppCommand::SaveSetting {
            save: SaveKey::Setting {
                path: vec!["tui".into(), "bootAnimation".into()],
            },
            value: json!(false),
        }]
    );
}

#[test]
fn a_new_set_of_rows_from_the_host_keeps_the_cursor_on_its_row() {
    let mut app = open_tab(rows());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    sent(&mut app);
    // The host saves and sends the rows again, with the new value: the cursor is still on the thinking row.
    let mut saved = rows();
    saved[1].value = json!("high");
    app.handle_ui(
        UiRequest::SetCommandData(Box::new(CommandData {
            settings: saved,
            ..CommandData::default()
        })),
        Instant::now(),
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut app),
        [AppCommand::SaveSetting {
            save: SaveKey::Session {
                key: SessionKey::Thinking,
            },
            value: json!("medium"),
        }],
        "Enter on the thinking row moves it from high back to medium"
    );
}

/// A Settings row of the Theme choices, saved as the top-level `theme`.
fn theme_row(choices: &[&str], value: &str) -> SettingRow {
    SettingRow {
        section: crate::settings::Section::Harness,
        owner: None,
        id: "theme".into(),
        group: "View".into(),
        label: "Theme".into(),
        kind: RowKind::Choice(choices.iter().map(|c| (*c).to_owned()).collect()),
        value: json!(value),
        help: "About the theme.".into(),
        warn: None,
        save: Some(SaveKey::Setting {
            path: vec!["theme".into()],
        }),
    }
}

#[test]
fn a_theme_is_drawn_at_once_as_the_cursor_moves_and_enter_saves_it() {
    let dir = tempfile::tempdir().unwrap();
    let loud = crate::theme::BUILTIN[0]
        .1
        .replace("\"name\": \"spidair-minimal\"", "\"name\": \"loud\"");
    std::fs::write(dir.path().join("loud.json"), loud).unwrap();
    let mut app = open_tab(vec![theme_row(&["dark", "loud"], "dark")]).with_themes_dir(dir.path().to_path_buf());
    press(&mut app, KeyCode::Right);
    assert_eq!(app.theme.name, "loud", "the whole screen is drawn in the choice");
    assert_eq!(sent(&mut app), [], "a preview is not saved");
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut app),
        [AppCommand::SaveSetting {
            save: SaveKey::Setting {
                path: vec!["theme".into()],
            },
            value: json!("loud"),
        }]
    );
}

#[test]
fn esc_draws_the_saved_theme_again_and_saves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let loud = crate::theme::BUILTIN[0]
        .1
        .replace("\"name\": \"spidair-minimal\"", "\"name\": \"loud\"");
    std::fs::write(dir.path().join("loud.json"), loud).unwrap();
    let mut app = open_tab(vec![theme_row(&["dark", "loud"], "dark")]).with_themes_dir(dir.path().to_path_buf());
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.theme.name, "spidair-minimal", "the saved theme (dark) is back");
    assert_eq!(sent(&mut app), [], "nothing is saved");
    assert!(
        app.side().focused(),
        "the first Esc undoes the preview and keeps the keys"
    );
}

/// The action bar: Restart and Update, each running its slash command.
fn action_bar() -> SettingRow {
    SettingRow {
        section: crate::settings::Section::Session,
        owner: None,
        id: "session.actions".into(),
        group: String::new(),
        label: String::new(),
        kind: RowKind::Buttons(vec![
            Button {
                label: "Manage skills".into(),
                tone: Tone::Accent,
                command: "skills".into(),
            },
            Button {
                label: "Restart".into(),
                tone: Tone::Accent,
                command: "restart".into(),
            },
            Button {
                label: "Update · 0.2.9".into(),
                tone: Tone::Ok,
                command: "update".into(),
            },
        ]),
        value: Value::Null,
        help: "About the actions.".into(),
        warn: None,
        save: None,
    }
}

#[test]
fn the_action_bar_runs_restart_and_update_as_their_slash_commands() {
    let mut app = open_tab(vec![action_bar()]);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [AppCommand::Update(String::new())]);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [AppCommand::Restart(String::new())]);
}

#[test]
fn the_manage_skills_button_opens_the_skills_popup() {
    let mut app = open_tab(vec![action_bar()]);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(&mut app),
        [AppCommand::SkillsData],
        "the button runs /skills, which opens the popup and asks for its skills"
    );
}

fn save_of(id: &str, value: Value) -> AppCommand {
    AppCommand::SaveSetting {
        save: SaveKey::Setting {
            path: id.split('.').map(str::to_owned).collect(),
        },
        value,
    }
}

fn set_rows(app: &mut App, settings: Vec<SettingRow>) {
    let data = CommandData {
        settings,
        ..CommandData::default()
    };
    app.handle_ui(UiRequest::SetCommandData(Box::new(data)), Instant::now());
}

fn type_keys(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

/// The host sends the rows after each save: with a filter on, the cursor stays on the row just changed.
#[test]
fn saved_rows_keep_the_cursor_on_its_row_under_a_filter() {
    let toggles: Vec<SettingRow> = (0..20)
        .map(|n| {
            let mut row = harness(&format!("tui.row{n:02}"), json!(false));
            row.label = if (14..18).contains(&n) { "pick" } else { "other" }.into();
            row.help = String::new();
            row
        })
        .collect();
    let mut app = open_tab(toggles.clone());
    type_keys(&mut app, "/pick");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [save_of("tui.row16", json!(true))]);
    set_rows(&mut app, toggles);
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [save_of("tui.row16", json!(true))]);
}

fn width_row(whole: bool, value: Value) -> SettingRow {
    let mut row = harness("panel.maxWidthPct", value);
    // Short, so that the error line is whole in the column.
    row.label = "Width".into();
    row.kind = RowKind::Number {
        min: Some(1.0),
        max: Some(100.0),
        step: 5.0,
        whole,
    };
    row
}

/// New rows while a number is typed keep what was typed.
#[test]
fn new_rows_keep_an_open_number_edit() {
    let mut app = open_tab(vec![width_row(true, json!(60))]);
    press(&mut app, KeyCode::Enter);
    type_keys(&mut app, "4");
    set_rows(&mut app, vec![width_row(true, json!(60))]);
    type_keys(&mut app, "5");
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [save_of("panel.maxWidthPct", json!(45))]);
}

/// A number that is being typed takes a paste too: its digits.
#[test]
fn a_paste_goes_into_an_open_number_edit() {
    let mut app = open_tab(vec![width_row(true, json!(60))]);
    press(&mut app, KeyCode::Enter);
    app.handle_terminal(Event::Paste("45\n".to_owned()), Instant::now());
    assert_eq!(app.editor.text(), "", "not into the prompt");
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [save_of("panel.maxWidthPct", json!(45))]);
}

/// A whole-number row refuses a fraction: its reader would drop it, or refuse to start on it.
#[test]
fn a_whole_number_row_refuses_a_fraction() {
    for (whole, typed, saved, said) in [
        (true, "62.5", None, "Whole numbers only, 1 to 100"),
        (true, "200", None, "must be a number from 1 to 100"),
        (false, "62.5", Some(json!(62.5)), ""),
    ] {
        let mut app = open_tab(vec![width_row(whole, json!(60))]);
        press(&mut app, KeyCode::Enter);
        type_keys(&mut app, typed);
        press(&mut app, KeyCode::Enter);
        let want: Vec<AppCommand> = saved
            .map(|value| save_of("panel.maxWidthPct", value))
            .into_iter()
            .collect();
        assert_eq!(sent(&mut app), want, "{whole} {typed}");
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 40)).unwrap();
        term.draw(|frame| app.draw(frame)).unwrap();
        let shown: String = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect();
        assert!(shown.contains(said), "{typed}: {shown}");
    }
}

/// A step from a fraction an older file holds lands on a whole number.
#[test]
fn a_step_on_a_whole_number_row_rounds() {
    let mut app = open_tab(vec![width_row(true, json!(62.5))]);
    press(&mut app, KeyCode::Right);
    assert_eq!(sent(&mut app), [save_of("panel.maxWidthPct", json!(68))]);
}

#[test]
fn a_release_the_host_found_turns_the_check_button_into_the_install() {
    let check = SettingRow {
        id: "session.update".into(),
        kind: RowKind::Buttons(vec![Button {
            label: "Check for new version".into(),
            tone: Tone::Ok,
            command: "update check".into(),
        }]),
        ..action_bar()
    };
    let mut app = open_tab(vec![check]);
    app.handle_ui(UiRequest::SetUpdate(Some("9.9.9".into())), Instant::now());
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [AppCommand::Update(String::new())]);
    app.handle_ui(UiRequest::SetUpdate(None), Instant::now());
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [AppCommand::Update("check".into())]);
}

/// A paste into the tab's filter is the filter's, not the prompt's.
#[test]
fn a_paste_into_the_filter_filters_the_rows() {
    let mut app = open_tab(rows());
    press(&mut app, KeyCode::Char('/'));
    app.handle_terminal(Event::Paste("About tui.bootAnimation\n".to_owned()), Instant::now());
    assert_eq!(app.editor.text(), "");
    // The first Enter ends the filter, the second flips the one row that is left.
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let save = SaveKey::Setting {
        path: vec!["tui".into(), "bootAnimation".into()],
    };
    assert_eq!(
        sent(&mut app),
        [AppCommand::SaveSetting {
            save,
            value: json!(false)
        }]
    );
}

/// The keys of a pinned folder's row save the whole list with the list it was, and the Files tab shows the new one at once.
#[test]
fn a_pinned_folder_moves_and_goes_by_keys_and_the_files_tab_has_the_list_at_once() {
    let texts = |pins: &[&str]| pins.iter().map(|&pin| pin.to_owned()).collect::<Vec<_>>();
    let mut settings = rows();
    settings.truncate(1);
    let mut app = open_tab(pins::with_pins(&settings, &texts(&["/a", "/b", "/c"])));
    let files = |app: &App| app.side.view::<FilesView>().expect("the Files tab").pins().to_vec();
    let saved = |before: &[&str], after: Value| AppCommand::SaveSetting {
        save: SaveKey::Pins { before: texts(before) },
        value: after,
    };
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    assert_eq!(sent(&mut app), [saved(&["/a", "/b", "/c"], json!(["/b", "/a", "/c"]))]);
    assert_eq!(files(&app), ["/b", "/a", "/c"].map(PathBuf::from));
    // The cursor went with the folder: Enter takes that one away.
    press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&mut app), [saved(&["/b", "/a", "/c"], json!(["/b", "/c"]))]);
    assert_eq!(files(&app), ["/b", "/c"].map(PathBuf::from));
}

/// A paste while the filter line has the keys is typed into it, as its letters would be: it used to go into the prompt.
#[test]
fn a_paste_goes_into_the_settings_filter() {
    let mut app = open_tab(rows());
    press(&mut app, KeyCode::Char('/'));
    app.handle_terminal(Event::Paste("bootAnimation\r".into()), Instant::now());
    assert_eq!(app.editor.text(), "", "nothing reaches the prompt");
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(160, 40)).expect("test terminal");
    term.draw(|frame| app.draw(frame)).expect("draw");
    let buf = term.backend().buffer();
    let shown: String = (0..40)
        .map(|y| (0..160).map(|x| buf[(x, y)].symbol()).chain(["\n"]).collect::<String>())
        .collect();
    assert!(
        shown.contains("⌕ [bootAnimation"),
        "the filter holds the paste:\n{shown}"
    );
}

#[test]
fn a_press_in_the_body_lights_the_row_and_a_press_beside_the_body_lights_nothing() {
    let selected = Theme::default().color(Token::SelectedBg);
    let mut app = open_tab(rows());
    let buf = drawn(&mut app, 160, 40);
    let (x, y) = cell_of(&buf, "About tui.bootAnimation");
    app.handle_terminal(mouse(MouseEventKind::Down(MouseButton::Left), x, y), Instant::now());
    let lit = drawn(&mut app, 160, 40);
    assert_eq!(
        lit[(x, y)].bg,
        selected,
        "the row under the held button is lit through the panel's press_at"
    );

    let mut app = open_tab(rows());
    let buf = drawn(&mut app, 160, 40);
    let (x, y) = cell_of(&buf, "About tui.bootAnimation");
    app.handle_terminal(mouse(MouseEventKind::Down(MouseButton::Left), 5, y), Instant::now());
    let beside = drawn(&mut app, 160, 40);
    assert_ne!(
        beside[(x, y)].bg,
        selected,
        "a press beside the side body lights nothing"
    );
}

#[test]
fn a_drag_from_a_button_is_no_click_and_puts_its_light_out() {
    let theme = Theme::default();
    let accent = theme.fg(Token::Accent).fg;
    let text = theme.fg(Token::Text).fg;
    let mut app = open_tab(vec![action_bar()]);
    let buf = drawn(&mut app, 160, 40);
    let (x, y) = cell_of(&buf, "Restart");
    assert_eq!(Some(buf[(x, y)].fg), accent, "Restart starts unfocused");
    app.handle_terminal(mouse(MouseEventKind::Down(MouseButton::Left), x, y), Instant::now());
    let lit = drawn(&mut app, 160, 40);
    assert_eq!(Some(lit[(x, y)].fg), text, "Restart lights while the button is held");
    app.handle_terminal(
        mouse(MouseEventKind::Drag(MouseButton::Left), x + 10, y + 2),
        Instant::now(),
    );
    let dragged = drawn(&mut app, 160, 40);
    assert_eq!(Some(dragged[(x, y)].fg), accent, "the drag puts the button's light out");
    app.handle_terminal(
        mouse(MouseEventKind::Up(MouseButton::Left), x + 10, y + 2),
        Instant::now(),
    );
    assert!(sent(&mut app).is_empty(), "a drag does not press the button");
}
